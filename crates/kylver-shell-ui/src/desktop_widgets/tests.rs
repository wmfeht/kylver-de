// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::desktop_widgets::color::Rgba;
use kylver_core::desktop_widgets::mesh::{MAX_RASTER_DIM, MeshGrid, MeshPoint};
use kylver_core::desktop_widgets::placement::{SnapAxis, SnapGuide};
use kylver_kit::look::KylverLook;
use kylver_luau::desktop::{
    DesktopNode, DesktopNodeKind, DesktopPaint, DesktopScene, InteractiveKind,
};
use kylver_shell_core::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, ExternalConflictPrompt,
    WidgetHealthStatus,
};
use kylver_tokens::SemanticTokens;

use crate::lock_screen::linear_contrast_ratio;

use super::*;

fn sample_mesh() -> MeshGrid {
    let c = |r, g, b| Rgba { r, g, b, a: 1.0 };
    MeshGrid::new(
        2,
        2,
        vec![
            MeshPoint::new(0.0, 0.0, c(0.1, 0.2, 0.4)),
            MeshPoint::new(1.0, 0.0, c(0.2, 0.6, 0.9)),
            MeshPoint::new(0.0, 1.0, c(0.5, 0.3, 0.8)),
            MeshPoint::new(1.0, 1.0, c(0.9, 0.5, 0.4)),
        ],
    )
    .expect("valid 2x2 mesh")
}

fn leaf_node(key: &str, box_rect: [f32; 4], kind: DesktopNodeKind) -> DesktopNode {
    DesktopNode {
        key: key.to_owned(),
        box_rect: Some(box_rect),
        opacity: 1.0,
        clip: false,
        transform: None,
        tween: None,
        keyframes: None,
        loop_track: None,
        kind,
    }
}

fn sample_scene() -> DesktopScene {
    let bg = leaf_node(
        "bg",
        [0.0, 0.0, 640.0, 640.0],
        DesktopNodeKind::Rect {
            radius: 12.0,
            fill: Some(DesktopPaint::Mesh(sample_mesh())),
            stroke: None,
        },
    );
    let time = leaf_node(
        "time",
        [0.0, 0.0, 200.0, 60.0],
        DesktopNodeKind::Text {
            x: 100.0,
            y: 30.0,
            text: "18:42".to_owned(),
            font: None,
            size: Some(48.0),
            align: "center".to_owned(),
            color: Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            tabular: true,
            weight: None,
            max_width: None,
        },
    );
    let pause = leaf_node(
        "pause",
        [10.0, 10.0, 48.0, 32.0],
        DesktopNodeKind::Button {
            label: "Pause".to_owned(),
            disabled: false,
            pressed: false,
            on_activate: None,
        },
    );
    DesktopScene {
        root: leaf_node(
            "root",
            [0.0, 0.0, 640.0, 640.0],
            DesktopNodeKind::Scene {
                children: vec![bg, time, pause],
            },
        ),
        node_count: 4,
        mesh_count: 1,
        track_count: 0,
        path_segments: 0,
        hit_rects: Vec::new(),
    }
}

#[test]
fn scene_lowering_supports_accelerated_and_bounded_cpu_compat_tiles() {
    let look = KylverLook::from_tokens(&SemanticTokens::default());
    let scene = sample_scene();

    let accel = lower_desktop_scene(
        &LowerSceneInput {
            scene: &scene,
            look: &look,
            widget_slot: 0,
            placement_id: "clock-1",
            scene_seq: 1,
            generation: 1,
            bounds: [0.0, 0.0, 640.0, 640.0],
            z_order: 10,
            opacity: 1.0,
            interactive: true,
            private: false,
            focused_key: Some("pause"),
            hovered_key: None,
            pressed_key: None,
            path: LoweringPath::Accelerated,
        },
        None,
    )
    .expect("accelerated lower");
    assert_eq!(accel.revision.meshes.len(), 1);
    assert_eq!(accel.texts.len(), 1);
    assert!(accel.texts[0].tabular);
    assert_eq!(accel.hits.len(), 1);
    assert_eq!(accel.hits[0].kind, InteractiveKind::Button);
    assert!(accel.hits[0].outline_color.is_some());
    assert_eq!(accel.accessible_actions.len(), 1);

    let mut cache = CpuMeshTileCache::new();
    let compat = lower_desktop_scene(
        &LowerSceneInput {
            scene: &scene,
            look: &look,
            widget_slot: 0,
            placement_id: "clock-1",
            scene_seq: 1,
            generation: 1,
            bounds: [0.0, 0.0, 640.0, 640.0],
            z_order: 10,
            opacity: 1.0,
            interactive: true,
            private: false,
            focused_key: None,
            hovered_key: None,
            pressed_key: None,
            path: LoweringPath::StaticCompat,
        },
        Some(&mut cache),
    )
    .expect("compat lower");
    assert!(compat.revision.meshes.is_empty());
    assert_eq!(compat.compat_tiles.len(), 1);
    assert_eq!(compat.compat_tiles[0].1.width, MAX_RASTER_DIM);
    assert_eq!(compat.compat_tiles[0].1.height, MAX_RASTER_DIM);
}

#[test]
fn chrome_palette_enforces_style_guide_contrast_and_targets() {
    assert_eq!(EDITOR_ACTION_HEIGHT_PX, 32.0);
    const { assert!(MIN_HIT_TARGET_PX >= 24.0) };
    const { assert!(EDITOR_HANDLE_SIZE_PX >= 24.0) };

    let look = KylverLook::from_tokens(&SemanticTokens::default());
    let palette = DesktopChromePalette::from_look(&look);
    assert!(linear_contrast_ratio(palette.text_strong, palette.surface_elevated) >= 4.5);
    assert!(linear_contrast_ratio(palette.text_base, palette.surface_raised) >= 4.5);
    assert!(linear_contrast_ratio(palette.text_muted, palette.surface_elevated) >= 4.5);
    assert!(linear_contrast_ratio(palette.text_danger, palette.surface_elevated) >= 4.5);
}

fn sample_inspector() -> PlacementInspectorModel {
    PlacementInspectorModel {
        placement: DesktopWidgetPlacement {
            id: "tide-1".to_owned(),
            plugin: "local.tide".to_owned(),
            output: "primary".to_owned(),
            workspace: "all".to_owned(),
            anchor: ConfigAnchor::TopLeft,
            offset: [96.0, 90.0],
            size: [320.0, 320.0],
            z: 10,
            opacity: 1.0,
            interactive: true,
            enabled: true,
            private: false,
            settings: BTreeMap::new(),
        },
        resolved_rect: [96.0, 90.0, 320.0, 320.0],
        health: WidgetHealthStatus::Quarantined {
            message: "boom".to_owned(),
        },
        last_error: Some("boom".to_owned()),
        settings: vec![PluginSettingField {
            key: "accent".to_owned(),
            label: "Accent".to_owned(),
            value_display: "Theme".to_owned(),
            follow_theme: true,
            has_override: false,
        }],
        accessible_actions: vec![AccessibleWidgetAction {
            key: "mode".to_owned(),
            label: "Calm colors".to_owned(),
            role: "button",
            disabled: false,
            pressed: false,
        }],
        audit_summary: vec![AuditSummaryRow {
            rule_id: "play-pause".to_owned(),
            outcome: "Allowed".to_owned(),
            timing_ms: 4,
            byte_count: 16,
        }],
    }
}

#[test]
fn editor_overlay_renders_inspector_chooser_permissions_and_conflict() {
    let look = KylverLook::from_tokens(&SemanticTokens::default());
    let model = DesktopEditorOverlayModel {
        editing: true,
        show_chooser: true,
        chooser_items: vec![WidgetChooserItem {
            id: "local.tide".to_owned(),
            title: "Tide".to_owned(),
            author_source: "bundled".to_owned(),
            version: "1.0.0".to_owned(),
            fixture_preview_label: "Fixture 18:42".to_owned(),
            missing_permissions: vec!["ipc:play-pause".to_owned()],
        }],
        selected: Some(sample_inspector()),
        snap_guides: vec![SnapGuide {
            axis: SnapAxis::Vertical,
            position: 96.0,
        }],
        permission_modal: Some(PermissionApprovalModalState {
            placement_id: "tide-1".to_owned(),
            plugin_title: "Tide".to_owned(),
            rules: vec![PermissionRulePrompt {
                rule_id: "uptime".to_owned(),
                kind_label: "process.run".to_owned(),
                target_or_command: "/usr/bin/uptime".to_owned(),
                args_display: vec!["--pretty".to_owned()],
                trigger: "timer".to_owned(),
                frequency: "60s".to_owned(),
                returned_data: "stdout".to_owned(),
                plugin_origin: "user".to_owned(),
                reason: Some("Display uptime".to_owned()),
            }],
        }),
        conflict_prompt: Some(ExternalConflictPrompt {
            disk_digest: "d2".to_owned(),
            conflicting_ids: vec!["tide-1".to_owned()],
            external_config: DesktopWidgetsConfig::default(),
        }),
        last_save_error: Some("save failed".to_owned()),
    };

    let el = render_desktop_editor_overlay(&model, &look);
    assert_eq!(el.key.as_deref(), Some("desktop-editor-overlay"));
}
