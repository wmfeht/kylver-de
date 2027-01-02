// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::{
    AngleArc, Channel, Easing, EvalRequest, Keyframe, LoopDirection, MIN_CELL_JACOBIAN, MeshGrid,
    MeshPoint, MeshTransitionMode, PropertyKey, RetargetConfig, RetargetRequest, RetargetedTrack,
    Rgba, TrackEvalContext, TrackKind, classify_mesh_transition, detect_track_conflicts,
    interpolate_angle_cw_deg, interpolate_mesh_grid, sample_mesh_transition,
};

use super::mesh_oracle::{CheckErr, GridSpec, assert_premul_valid, build_valid_grid, fail};
use super::rng::Rng64;

const SAMPLE_STEPS: usize = 100;
const PARAM_CORNERS: [(f64, f64); 4] = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];

pub struct TransitionSpec {
    pub dim: usize,
    pub seed: u64,
    pub crossfade: bool,
}

pub struct AngleSpec {
    pub seed: u64,
    pub reduced_motion: bool,
}

pub fn check_transition_safety(spec: TransitionSpec) -> Result<(), CheckErr> {
    let from = build_valid_grid(GridSpec {
        dim: spec.dim,
        seed: spec.seed,
        jitter_scale: 0.20,
    })?;
    let to = build_valid_grid(GridSpec {
        dim: spec.dim,
        seed: spec.seed.wrapping_add(0x5151),
        jitter_scale: 0.20,
    })?;
    check_pair_transition(&from, &to, spec.crossfade)?;
    if spec.dim >= 3 {
        check_folding_pair_rejected(spec.crossfade)?;
    }
    check_cross_topology_rejected(spec.crossfade)
}

fn check_pair_transition(from: &MeshGrid, to: &MeshGrid, crossfade: bool) -> Result<(), CheckErr> {
    let mode = classify_mesh_transition(from, to, crossfade);
    let fold_found = has_intermediate_fold(from, to);
    let incompatible = !from.same_topology(to) || fold_found;
    match mode {
        MeshTransitionMode::Interpolate if fold_found => {
            return Err(fail(
                "transition-fold-not-interpolated",
                "classifier chose Interpolate despite intermediate cell fold",
            ));
        }
        MeshTransitionMode::Interpolate => verify_dense_interpolation(from, to)?,
        MeshTransitionMode::Crossfade if !crossfade => {
            return Err(fail(
                "transition-respects-no-crossfade",
                "returned Crossfade when allow_crossfade=false",
            ));
        }
        MeshTransitionMode::Snap if crossfade && incompatible => {
            return Err(fail(
                "transition-uses-crossfade",
                "returned Snap when allow_crossfade=true",
            ));
        }
        _ => {}
    }
    verify_transition_samples(from, to, mode)
}

fn grid_has_degenerate_cell(grid: &MeshGrid) -> bool {
    for r in 0..(grid.rows() - 1) {
        for c in 0..(grid.cols() - 1) {
            let cell = grid.cell(r, c);
            if PARAM_CORNERS
                .iter()
                .any(|&(u, v)| cell.jacobian_det(u, v) < MIN_CELL_JACOBIAN)
            {
                return true;
            }
        }
    }
    false
}

fn has_intermediate_fold(from: &MeshGrid, to: &MeshGrid) -> bool {
    if !from.same_topology(to) {
        return true;
    }
    (0..=SAMPLE_STEPS).any(|step| {
        let t = step as f32 / SAMPLE_STEPS as f32;
        raw_lerp_grid(from, to, t).is_none_or(|grid| grid_has_degenerate_cell(&grid))
    })
}

fn raw_lerp_grid(from: &MeshGrid, to: &MeshGrid, t: f32) -> Option<MeshGrid> {
    let inv = 1.0 - t;
    let pts = from
        .points()
        .iter()
        .zip(to.points().iter())
        .map(|(a, b)| {
            MeshPoint::new(
                a.x * inv + b.x * t,
                a.y * inv + b.y * t,
                Rgba::from_array([
                    a.color.r * inv + b.color.r * t,
                    a.color.g * inv + b.color.g * t,
                    a.color.b * inv + b.color.b * t,
                    a.color.a * inv + b.color.a * t,
                ]),
            )
        })
        .collect();
    MeshGrid::new(from.rows(), from.cols(), pts).ok()
}

fn verify_dense_interpolation(from: &MeshGrid, to: &MeshGrid) -> Result<(), CheckErr> {
    for step in 0..=SAMPLE_STEPS {
        let t = step as f32 / SAMPLE_STEPS as f32;
        let mid = interpolate_mesh_grid(from, to, t)
            .map_err(|e| fail("interp-step-valid", format!("t={t}: {e:?}")))?;
        mid.validate()
            .map_err(|e| fail("interp-step-validate", format!("t={t}: {e:?}")))?;
        if grid_has_degenerate_cell(&mid) {
            return Err(fail(
                "interp-jacobian-min",
                format!("t={t} produced degenerate cell below {MIN_CELL_JACOBIAN}"),
            ));
        }
    }
    Ok(())
}

fn verify_transition_samples(
    from: &MeshGrid,
    to: &MeshGrid,
    mode: MeshTransitionMode,
) -> Result<(), CheckErr> {
    for &t in &[0.0_f32, 0.5, 1.0] {
        let sample = sample_mesh_transition(from, to, (t, mode), (0.5, 0.5))
            .ok_or_else(|| fail("transition-sample-present", format!("t={t} mode={mode:?}")))?;
        assert_premul_valid(sample, "transition-sample")?;
    }
    Ok(())
}

fn make_3x3(pts: &[(f32, f32)]) -> Result<MeshGrid, CheckErr> {
    let white = Rgba::from_array([1.0, 1.0, 1.0, 1.0]);
    let v = pts
        .iter()
        .map(|&(x, y)| MeshPoint::new(x, y, white))
        .collect();
    MeshGrid::new(3, 3, v).map_err(|e| fail("fold-endpoint-valid", format!("{e:?}")))
}

fn check_folding_pair_rejected(crossfade: bool) -> Result<(), CheckErr> {
    let a = make_3x3(&[
        (0.0, 0.0),
        (0.1, 0.0),
        (1.0, 0.0),
        (0.0, 0.9),
        (0.2, 0.2),
        (1.0, 0.5),
        (0.0, 1.0),
        (0.5, 1.0),
        (1.0, 1.0),
    ])?;
    let b = make_3x3(&[
        (0.0, 0.0),
        (0.9, 0.0),
        (1.0, 0.0),
        (0.0, 0.1),
        (0.2, 0.2),
        (1.0, 0.5),
        (0.0, 1.0),
        (0.5, 1.0),
        (1.0, 1.0),
    ])?;
    check_pair_transition(&a, &b, crossfade)?;
    if classify_mesh_transition(&a, &b, crossfade) == MeshTransitionMode::Interpolate {
        return Err(fail(
            "swapped-quad-not-interpolated",
            "interior fold at t=0.5 must not interpolate",
        ));
    }
    Ok(())
}

fn check_cross_topology_rejected(crossfade: bool) -> Result<(), CheckErr> {
    let g2 = build_valid_grid(GridSpec {
        dim: 2,
        seed: 11,
        jitter_scale: 0.0,
    })?;
    let g3 = build_valid_grid(GridSpec {
        dim: 3,
        seed: 12,
        jitter_scale: 0.0,
    })?;
    let expected = if crossfade {
        MeshTransitionMode::Crossfade
    } else {
        MeshTransitionMode::Snap
    };
    if classify_mesh_transition(&g2, &g3, crossfade) != expected {
        return Err(fail("cross-topology-mode", "unexpected transition mode"));
    }
    if interpolate_mesh_grid(&g2, &g3, 0.5).is_ok() {
        return Err(fail(
            "cross-topology-interp-err",
            "cross-topology interpolation must fail",
        ));
    }
    Ok(())
}

pub fn check_angle_and_retarget(spec: AngleSpec) -> Result<(), CheckErr> {
    let mut rng = Rng64::new(spec.seed);
    check_angle_wraparound(&mut rng)?;
    check_retarget_deadline(spec.reduced_motion)?;
    check_track_conflicts()?;
    check_spring_geometry()?;
    check_loop_reduced_motion(spec.reduced_motion)
}

fn check_angle_wraparound(rng: &mut Rng64) -> Result<(), CheckErr> {
    let from = rng.range_f32(-360.0, 720.0);
    let to = rng.range_f32(-360.0, 720.0);
    check_monotone_cw(from, to)?;
    check_monotone_cw(359.0, 0.0)
}

fn check_monotone_cw(from: f32, to: f32) -> Result<(), CheckErr> {
    let arc = AngleArc::new(from, to);
    let start = from.rem_euclid(360.0);
    let total = (to.rem_euclid(360.0) - start).rem_euclid(360.0);
    let mut prev_progress = -1.0_f32;
    for step in 0..=32 {
        let angle = interpolate_angle_cw_deg(arc, Channel(step as f32 / 32.0));
        if !(0.0..360.0).contains(&angle) {
            return Err(fail("angle-in-range", format!("angle={angle}")));
        }
        let prog = (angle - start).rem_euclid(360.0);
        if prog + 1e-3 < prev_progress || prog > total + 1e-3 {
            return Err(fail(
                "angle-monotone-cw",
                format!("from={from} to={to} prog={prog} prev={prev_progress} total={total}"),
            ));
        }
        prev_progress = prog;
    }
    Ok(())
}

fn check_retarget_deadline(reduced_motion: bool) -> Result<(), CheckErr> {
    let mut track = RetargetedTrack::settled(1.0, 1000);
    let cfg = RetargetConfig {
        duration_ms: 900,
        easing: Easing::Linear,
        reduced_motion,
    };
    let changed = track.retarget(RetargetRequest {
        new_target: 0.35,
        now_ms: 3500,
        cfg,
    });
    if !changed {
        return Err(fail("retarget-changed", "expected retarget to apply"));
    }
    let deadline = track.deadline_ms();
    let expected = if reduced_motion { 3500 } else { 4400 };
    if deadline != expected {
        return Err(fail(
            "retarget-deadline",
            format!("expected {expected}, got {deadline}"),
        ));
    }
    let noop = track.retarget(RetargetRequest {
        new_target: 0.35,
        now_ms: 4000,
        cfg,
    });
    if noop || track.deadline_ms() != deadline {
        return Err(fail(
            "retarget-noop-preserves-deadline",
            "unchanged retarget must preserve deadline",
        ));
    }
    Ok(())
}

fn check_track_conflicts() -> Result<(), CheckErr> {
    let k1 = PropertyKey::new("dial", "opacity");
    let k2 = PropertyKey::new("dial", "rotate_deg");
    if detect_track_conflicts(&[k1.clone(), k2]).is_err() {
        return Err(fail("distinct-tracks-ok", "rejected distinct keys"));
    }
    if detect_track_conflicts(&[k1.clone(), k1]).is_ok() {
        return Err(fail("dup-tracks-rejected", "accepted duplicate writer"));
    }
    Ok(())
}

fn check_spring_geometry() -> Result<(), CheckErr> {
    let spring = Easing::Spring {
        stiffness: 250.0,
        damping: 12.0,
    };
    for step in 0..=40 {
        let v = spring.sample_geometry(Channel(step as f32 / 40.0));
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Err(fail("spring-geometry-clamped", format!("v={v}")));
        }
    }
    Ok(())
}

fn check_loop_reduced_motion(reduced_motion: bool) -> Result<(), CheckErr> {
    let lp = TrackKind::Loop {
        keyframes: vec![
            Keyframe {
                offset: 0.0,
                value: 0.45,
            },
            Keyframe {
                offset: 1.0,
                value: 0.85,
            },
        ],
        period_ms: 4000,
        direction: LoopDirection::Forward,
        rest: 0.65,
    };
    let s = lp.evaluate(EvalRequest {
        start_ms: 0,
        ctx: TrackEvalContext {
            now_ms: 1500,
            reduced_motion,
            clock_discontinuity: false,
        },
    });
    let frozen_ok = !s.active && (s.value - 0.65).abs() <= 1e-6;
    if reduced_motion && !frozen_ok {
        return Err(fail("loop-reduced-motion-rest", format!("{s:?}")));
    }
    Ok(())
}
