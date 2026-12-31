// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_services::{AudioStreamDirection, ObservedRoute};
use kylver_shell_core::CpuPanelRuntime;
use rune::render::{KIND_RECT, KIND_SEGMENT};

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::pages::audio::model::build_app_entries;
use crate::state::{AudioMoveIntent, SettingsPage, SettingsState};
use crate::{APP_ID, view};

fn old_clamped_cubic(from: [f32; 2], to: [f32; 2]) -> [[f32; 2]; 4] {
    let dx = (to[0] - from[0]).abs();
    let handle = (dx * 0.45).clamp(24.0, 96.0);
    let dir = if to[0] >= from[0] { 1.0 } else { -1.0 };
    [
        from,
        [from[0] + handle * dir, from[1]],
        [to[0] - handle * dir, to[1]],
        to,
    ]
}

fn max_midpoint_error(from: [f32; 2], to: [f32; 2], pts: &[[f32; 2]]) -> f32 {
    let dx = (to[0] - from[0]).abs();
    let handle = cable_handle_length(dx);
    let dir = if to[0] >= from[0] { 1.0 } else { -1.0 };
    let ctrl = [
        from,
        [from[0] + handle * dir, from[1]],
        [to[0] - handle * dir, to[1]],
        to,
    ];
    let n = pts.len() - 1;
    (0..n)
        .map(|i| {
            let mid_chord = [
                (pts[i][0] + pts[i + 1][0]) * 0.5,
                (pts[i][1] + pts[i + 1][1]) * 0.5,
            ];
            let mid_curve = eval_cubic(ctrl, (i as f32 + 0.5) / n as f32);
            (mid_curve[0] - mid_chord[0]).hypot(mid_curve[1] - mid_chord[1])
        })
        .fold(0.0_f32, f32::max)
}

fn color_matches(actual: [f32; 4], expected: Color) -> bool {
    let a = expected.a;
    let premul = [
        rune::color::srgb_encode(expected.r) * a,
        rune::color::srgb_encode(expected.g) * a,
        rune::color::srgb_encode(expected.b) * a,
        a,
    ];
    actual
        .iter()
        .zip(premul)
        .all(|(x, y)| (x - y).abs() <= 0.02)
}

fn point_in_rect(pt: [f32; 2], rect: [f32; 4]) -> bool {
    pt[0] >= rect[0] - 4.0
        && pt[0] <= rect[0] + rect[2] + 4.0
        && pt[1] >= rect[1] - 4.0
        && pt[1] <= rect[1] + rect[3] + 4.0
}

fn segment_endpoints(inst: &rune::render::Instance) -> ([f32; 2], [f32; 2]) {
    let [x0, y0, dx, dy] = inst.rect;
    ([x0, y0], [x0 + dx, y0 + dy])
}

fn segment_matches_width(inst: &rune::render::Instance, stroke_width: f32) -> bool {
    (inst.params[0] - stroke_width * 0.5).abs() <= 0.05
}

fn collect_all_four_cable_scene(
    state: &SettingsState,
) -> (
    AudioGraphGeometry,
    BTreeMap<u32, PendingAudioMove>,
    ActiveAudioWireDrag,
) {
    let mut geometry = AudioGraphGeometry::default();
    let _ = geometry.record_canvas_rect([0.0, 0.0, 900.0, 420.0]);
    let _ = geometry.record_device_socket(41, [820.0, 90.0]);
    let _ = geometry.record_device_socket(42, [820.0, 260.0]);
    let _ = geometry.record_device_socket(51, [80.0, 120.0]);
    let _ = geometry.record_app_socket(61, AudioStreamDirection::Playback, [560.0, 100.0]);
    let _ = geometry.record_app_socket(62, AudioStreamDirection::Playback, [560.0, 200.0]);
    let _ = geometry.record_app_socket(63, AudioStreamDirection::Playback, [560.0, 310.0]);
    let _ = geometry.record_app_socket(71, AudioStreamDirection::Record, [340.0, 220.0]);
    let _ = geometry.record_app_socket(72, AudioStreamDirection::Record, [340.0, 140.0]);

    let pending_move = PendingAudioMove {
        request_id: "req-62".to_owned(),
        stream: state.audio.stream_handle(62).expect("stream 62"),
        direction: AudioStreamDirection::Playback,
        app_label: "Spotify".to_owned(),
        from_device: state.audio.device_handle(41),
        from_label: "HD 600".to_owned(),
        to_device: state.audio.device_handle(42).expect("device 42"),
        to_label: "Desk speakers".to_owned(),
        dispatched_at: std::time::Instant::now(),
        stage: crate::state::PendingMoveStage::Connecting,
        reply_received: false,
        was_undo: false,
        restore_saved_route: None,
    };
    let mut pending = BTreeMap::new();
    pending.insert(62, pending_move);

    let drag = ActiveAudioWireDrag {
        stream: state.audio.stream_handle(63).expect("stream 63"),
        direction: AudioStreamDirection::Playback,
        entry_id: "stream-63".to_owned(),
        app_label: "Firefox".to_owned(),
        source_socket_key: "audio-socket-out-63".to_owned(),
        current_device_id: state.audio.stream_route(63).direct_device_id(),
        start_window: [560.0, 310.0],
        pointer_window: [780.0, 190.0],
        dragging: true,
        snapped_device_id: None,
    };
    (geometry, pending, drag)
}

#[test]
fn handle_length_scales_proportionally_across_narrow_medium_and_wide_gaps() {
    assert_eq!(cable_handle_length(0.0), 0.0);
    assert_eq!(cable_handle_length(16.0), 12.0);
    assert_eq!(cable_handle_length(-16.0), 12.0);
    assert_eq!(cable_handle_length(64.0), 48.0);
    assert_eq!(cable_handle_length(120.0), 90.0);
    assert_eq!(cable_handle_length(200.0), 150.0);
    assert_eq!(cable_handle_length(400.0), 300.0);
    assert_eq!(cable_handle_length(600.0), 450.0);
    assert!(cable_handle_length(400.0) > 96.0);
    assert!(cable_handle_length(600.0) > cable_handle_length(400.0));
}

#[test]
fn adaptive_bezier_steps_scale_smoothly_and_handle_axis_aligned_lines() {
    assert_eq!(cable_bezier_steps([10.0, 20.0], [10.0, 20.0]), 1);
    assert_eq!(cable_bezier_steps([0.0, 50.0], [600.0, 50.0]), 1);
    assert_eq!(cable_bezier_steps([50.0, 0.0], [50.0, 300.0]), 1);
    assert_eq!(cable_bezier_steps([f32::NAN, 0.0], [100.0, 50.0]), 1);
    assert_eq!(cable_bezier_steps([0.0, f32::INFINITY], [100.0, 50.0]), 1);
    assert_eq!(cable_bezier_steps([0.0, 0.0], [f32::NEG_INFINITY, 50.0]), 1);

    let tiny = cable_bezier_steps([0.0, 0.0], [4.0, 4.0]);
    let narrow = cable_bezier_steps([0.0, 0.0], [64.0, 120.0]);
    let medium = cable_bezier_steps([0.0, 0.0], [200.0, 160.0]);
    let wide = cable_bezier_steps([0.0, 0.0], [500.0, 240.0]);
    let huge = cable_bezier_steps([0.0, 0.0], [2000.0, 1000.0]);

    assert_eq!(tiny, MIN_BEZIER_STEPS);
    assert!(narrow > tiny && narrow < medium);
    assert!(medium < wide);
    assert_eq!(huge, MAX_BEZIER_STEPS);
}

#[test]
fn sampled_cable_endpoints_monotonicity_sharpness_and_chord_error() {
    let straight = sample_cubic_cable([10.0, 20.0], [310.0, 20.0]);
    assert_eq!(straight, vec![[10.0, 20.0], [310.0, 20.0]]);

    for (from, to) in [
        ([0.0, 0.0], [64.0, 120.0]),
        ([0.0, 0.0], [200.0, 160.0]),
        ([0.0, 0.0], [400.0, 120.0]),
        ([400.0, 120.0], [0.0, 0.0]),
    ] {
        let pts = sample_cubic_cable(from, to);
        assert_eq!(pts.len(), cable_bezier_steps(from, to) + 1);
        assert_eq!(pts[0], from);
        assert_eq!(pts[pts.len() - 1], to);

        let x_dir = if to[0] > from[0] { 1.0 } else { -1.0 };
        let y_dir = if to[1] > from[1] { 1.0 } else { -1.0 };
        for pair in pts.windows(2) {
            assert!((pair[1][0] - pair[0][0]) * x_dir > 0.0);
            assert!((pair[1][1] - pair[0][1]) * y_dir >= 0.0);
        }

        let err = max_midpoint_error(from, to, &pts);
        assert!(
            err <= BEZIER_TOLERANCE_PX,
            "expected chord error <= {BEZIER_TOLERANCE_PX}, got {err} for {from:?}->{to:?}"
        );
    }

    let wide_from = [0.0, 0.0];
    let wide_to = [400.0, 120.0];
    let new_pts = sample_cubic_cable(wide_from, wide_to);
    let old_ctrl = old_clamped_cubic(wide_from, wide_to);
    let old_x_at_10pct_y = (0..=400)
        .map(|i| eval_cubic(old_ctrl, i as f32 / 400.0))
        .find(|p| p[1] >= 12.0)
        .expect("old x at 10% y")[0];
    let new_x_at_10pct_y = new_pts
        .iter()
        .find(|p| p[1] >= 12.0)
        .expect("new x at 10% y")[0];
    assert!(
        new_x_at_10pct_y > old_x_at_10pct_y + 30.0,
        "expected sharper horizontal lead-in than clamped 0.45 handle (new={new_x_at_10pct_y}, old={old_x_at_10pct_y})"
    );

    let extreme_pts = sample_cubic_cable([0.0, 0.0], [1200.0, 400.0]);
    assert!(max_midpoint_error([0.0, 0.0], [1200.0, 400.0], &extreme_pts) <= 0.35);
}

fn has_cable(
    cables: &[CableSpec],
    from: [f32; 2],
    to: [f32; 2],
    flags: (bool, bool, bool),
) -> bool {
    cables
        .iter()
        .any(|c| c.from == from && c.to == to && (c.selected, c.dashed, c.accent) == flags)
}

fn assert_four_cable_variants_collected(state: &SettingsState, scene: &CableScene<'_>) {
    let cables = collect_cables(scene);
    assert_eq!(
        state.audio_routing.selected_entry_id.as_deref(),
        Some("call-72-61")
    );
    let expected = [
        ([80.0, 120.0], [340.0, 220.0], (false, false, false)),
        ([560.0, 100.0], [820.0, 90.0], (true, false, true)),
        ([560.0, 310.0], [780.0, 190.0], (true, false, true)),
        ([560.0, 200.0], [820.0, 260.0], (true, true, true)),
        ([560.0, 200.0], [820.0, 90.0], (false, true, false)),
    ];
    for (from, to, flags) in expected {
        assert!(
            has_cable(&cables, from, to, flags),
            "missing cable {from:?}->{to:?} {flags:?} in {cables:?}"
        );
    }
}

fn build_four_cable_runtime(state: SettingsState) -> rune::Runtime<SettingsState> {
    let mut rt = rune::Runtime::new(
        state,
        |s: &SettingsState, _| {
            let (geo, pend, active_drag) = collect_all_four_cable_scene(s);
            let list = build_app_entries(&s.audio);
            let bg = s.look.transparency.opaque(s.look.kit.c.bg_base);
            let sc = CableScene {
                snapshot: &s.audio,
                entries: &list,
                selected_entry_id: Some("call-72-61"),
                geometry: &geo,
                drag: Some(&active_drag),
                pending: &pend,
                canvas_bg: bg,
            };
            rune::el()
                .w(900.0)
                .h(420.0)
                .child(graph_background_and_cables(&s.look, &sc))
        },
        (900.0, 420.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn count_dot_grid_rects(instances: &[rune::render::Instance], rect: [f32; 4]) -> usize {
    instances
        .iter()
        .filter(|i| {
            i.params[1] == KIND_RECT
                && (1.5..=2.5).contains(&i.rect[2])
                && (1.5..=2.5).contains(&i.rect[3])
                && i.fill[3] > 0.05
                && point_in_rect([i.rect[0], i.rect[1]], rect)
        })
        .count()
}

fn assert_cable_segments_visible(
    instances: &[rune::render::Instance],
    bounds: [f32; 4],
    palette: CablePalette,
) {
    let segments: Vec<_> = instances
        .iter()
        .filter(|i| {
            let (a, b) = segment_endpoints(i);
            i.params[1] == KIND_SEGMENT && point_in_rect(a, bounds) && point_in_rect(b, bounds)
        })
        .collect();
    assert!(
        !segments.is_empty(),
        "expected KIND_SEGMENT cable instances in {bounds:?}"
    );
    for seg in &segments {
        assert!(seg.fill[3] > 0.5, "cable segment must be visible: {seg:?}");
    }
    assert!(
        segments
            .iter()
            .any(|s| segment_matches_width(s, 1.75) && color_matches(s.fill, palette.muted)),
        "expected regular/in-flight muted cable segments"
    );
    assert!(
        segments
            .iter()
            .any(|s| segment_matches_width(s, 2.8) && color_matches(s.fill, palette.accent)),
        "expected selected/pending/drag accent cable segments"
    );
    assert!(
        segments
            .iter()
            .any(|s| segment_matches_width(s, 7.0) && color_matches(s.fill, palette.canvas_bg)),
        "expected background halo segments under selected cables"
    );
}

fn count_dashed_gaps_in_region(
    instances: &[rune::render::Instance],
    accent: Color,
    region: [f32; 4],
) -> usize {
    let segs: Vec<_> = instances
        .iter()
        .filter(|i| {
            let (a, b) = segment_endpoints(i);
            i.params[1] == KIND_SEGMENT
                && segment_matches_width(i, 2.8)
                && color_matches(i.fill, accent)
                && point_in_rect(a, region)
                && point_in_rect(b, region)
        })
        .map(segment_endpoints)
        .collect();
    segs.windows(2)
        .filter(|pair| {
            let gap = (pair[1].0[0] - pair[0].1[0]).hypot(pair[1].0[1] - pair[0].1[1]);
            (GAP_LEN - 1.5..=GAP_LEN + 1.5).contains(&gap)
        })
        .count()
}

#[test]
fn canvas_emits_dot_grid_and_all_four_cable_types_with_visible_geometry() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let mut state = SettingsState::new(raw_host, SettingsPage::Audio);
    state.audio_routing.selected_entry_id = Some("call-72-61".to_owned());
    let (geometry, pending, drag) = collect_all_four_cable_scene(&state);
    let entries = build_app_entries(&state.audio);
    let look = state.look.clone();
    let canvas_bg = look.transparency.opaque(look.kit.c.bg_base);
    let palette = CablePalette {
        muted: readable_accent_ink(&look, canvas_bg, Color::TRANSPARENT, look.kit.c.text_muted),
        accent: look.kit.c.bg_accent,
        canvas_bg,
    };

    let scene = CableScene {
        snapshot: &state.audio,
        entries: &entries,
        selected_entry_id: state.audio_routing.selected_entry_id.as_deref(),
        geometry: &geometry,
        drag: Some(&drag),
        pending: &pending,
        canvas_bg,
    };
    assert_four_cable_variants_collected(&state, &scene);

    let rt = build_four_cable_runtime(state);
    let dot_rects = count_dot_grid_rects(&rt.instances, [0.0, 0.0, 900.0, 420.0]);
    assert!(dot_rects > 500, "expected dot grid rects, got {dot_rects}");
    assert_cable_segments_visible(&rt.instances, [0.0, 0.0, 900.0, 420.0], palette);

    let pending_gaps =
        count_dashed_gaps_in_region(&rt.instances, palette.accent, [560.0, 200.0, 260.0, 60.0]);
    assert!(
        pending_gaps >= 8,
        "expected emitted dashed pending cable gaps in rt.instances, got {pending_gaps}"
    );
}

#[test]
fn full_audio_graph_page_emits_dot_grid_and_cables_across_regular_selected_and_pending() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    raw_host.set_audio_defer_move_confirmation(true);
    let host: Arc<dyn KylverSettingsHost> = raw_host;
    let mut state = SettingsState::new(host, SettingsPage::Audio);
    let canvas_bg = state.look.transparency.opaque(state.look.kit.c.bg_base);
    let palette = CablePalette {
        muted: readable_accent_ink(
            &state.look,
            canvas_bg,
            Color::TRANSPARENT,
            state.look.kit.c.text_muted,
        ),
        accent: state.look.kit.c.bg_accent,
        canvas_bg,
    };
    state.audio_routing.selected_entry_id = Some("call-72-61".to_owned());
    state.audio_move_stream(AudioMoveIntent {
        stream_id: 62,
        direction: AudioStreamDirection::Playback,
        target_device_id: 42,
    });
    assert!(matches!(
        state.audio.stream_route(62),
        ObservedRoute::Direct { device_id: 41, .. }
    ));

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (1280.0, 900.0), 1.0)
        .expect("create Audio CpuPanelRuntime");
    let _ = rt
        .step_frame(0.0, kylver_protocol::shm_ring::PanelGlassSpec::default())
        .expect("layout frame");
    let _ = rt
        .step_frame(0.016, kylver_protocol::shm_ring::PanelGlassSpec::default())
        .expect("cables frame");

    let graph_rect = rt
        .runtime()
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("audio-routing-graph"))
        .map(|e| e.rect)
        .expect("audio-routing-graph rect");
    let dot_count = count_dot_grid_rects(rt.instances(), graph_rect);
    assert!(
        dot_count > 100,
        "expected dot grid in graph, got {dot_count}"
    );
    assert_cable_segments_visible(rt.instances(), graph_rect, palette);
}

#[test]
fn device_end_drag_keeps_app_socket_anchored_for_input_and_output() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let state = SettingsState::new(raw_host, SettingsPage::Audio);
    let entries = build_app_entries(&state.audio);
    let (mut geometry, _, _) = collect_all_four_cable_scene(&state);
    let _ = geometry.record_device_socket(52, [80.0, 290.0]);
    let canvas_bg = state.look.transparency.opaque(state.look.kit.c.bg_base);
    let empty_pending = BTreeMap::new();

    let output_drag = ActiveAudioWireDrag {
        stream: state.audio.stream_handle(61).expect("stream 61"),
        direction: AudioStreamDirection::Playback,
        entry_id: "call-72-61".to_owned(),
        app_label: "Discord".to_owned(),
        source_socket_key: "audio-device-socket-41".to_owned(),
        current_device_id: Some(41),
        start_window: [820.0, 90.0],
        pointer_window: [760.0, 180.0],
        dragging: true,
        snapped_device_id: None,
    };
    let output_scene = CableScene {
        snapshot: &state.audio,
        entries: &entries,
        selected_entry_id: Some("call-72-61"),
        geometry: &geometry,
        drag: Some(&output_drag),
        pending: &empty_pending,
        canvas_bg,
    };
    let output_cables = collect_cables(&output_scene);
    assert!(has_cable(
        &output_cables,
        [560.0, 100.0],
        [760.0, 180.0],
        (true, false, true)
    ));
    assert!(has_cable(
        &output_cables,
        [560.0, 100.0],
        [820.0, 90.0],
        (false, true, false)
    ));

    let input_drag = ActiveAudioWireDrag {
        stream: state.audio.stream_handle(71).expect("stream 71"),
        direction: AudioStreamDirection::Record,
        entry_id: "stream-71".to_owned(),
        app_label: "OBS Studio".to_owned(),
        source_socket_key: "audio-device-socket-51".to_owned(),
        current_device_id: Some(51),
        start_window: [80.0, 120.0],
        pointer_window: [100.0, 270.0],
        dragging: true,
        snapped_device_id: Some(52),
    };
    let input_scene = CableScene {
        snapshot: &state.audio,
        entries: &entries,
        selected_entry_id: Some("stream-71"),
        geometry: &geometry,
        drag: Some(&input_drag),
        pending: &empty_pending,
        canvas_bg,
    };
    let input_cables = collect_cables(&input_scene);
    assert!(has_cable(
        &input_cables,
        [340.0, 220.0],
        [80.0, 290.0],
        (true, false, true)
    ));
    assert!(has_cable(
        &input_cables,
        [80.0, 120.0],
        [340.0, 220.0],
        (false, true, false)
    ));
}
