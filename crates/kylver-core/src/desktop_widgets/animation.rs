// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Easing {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    Spring { stiffness: f32, damping: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SpringParams {
    stiffness: f32,
    damping: f32,
}

impl Easing {
    #[must_use]
    pub fn sample_geometry(self, t: f32) -> f32 {
        self.sample_raw(t).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn sample_visual(self, t: f32) -> f32 {
        self.sample_raw(t)
    }

    fn sample_raw(self, t: f32) -> f32 {
        let u = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => u,
            Self::EaseIn => u * u * u,
            Self::EaseOut => {
                let inv = 1.0 - u;
                1.0 - inv * inv * inv
            }
            Self::EaseInOut => {
                if u < 0.5 {
                    4.0 * u * u * u
                } else {
                    let inv = -2.0 * u + 2.0;
                    1.0 - inv * inv * inv * 0.5
                }
            }
            Self::Spring { stiffness, damping } => SpringParams { stiffness, damping }.sample(u),
        }
    }
}

impl SpringParams {
    fn sample(self, t: f32) -> f32 {
        if !(0.0..1.0).contains(&t) {
            return f32::from(t >= 1.0);
        }
        let k = self.stiffness.max(1.0);
        let omega = k.sqrt();
        let zeta = self.damping.max(0.0) / (2.0 * omega);
        let decay = (-zeta * omega * t).exp();
        if zeta < 1.0 {
            let wd = omega * (1.0 - zeta * zeta).sqrt();
            1.0 - decay * ((wd * t).cos() + (zeta * omega / wd) * (wd * t).sin())
        } else if (zeta - 1.0).abs() <= 1e-4 {
            1.0 - decay * (1.0 + omega * t)
        } else {
            let root = (zeta * zeta - 1.0).sqrt();
            let r1 = -omega * (zeta - root);
            let r2 = -omega * (zeta + root);
            1.0 - ((r2 * (r1 * t).exp() - r1 * (r2 * t).exp()) / (r2 - r1))
        }
    }
}

// Clockwise wraparound interpolation: 359 -> 0 travels forward through 360.
#[must_use]
pub fn interpolate_angle_cw_deg(from_deg: f32, to_deg: f32, t: f32) -> f32 {
    let start = from_deg.rem_euclid(360.0);
    let end = to_deg.rem_euclid(360.0);
    let delta = (end - start).rem_euclid(360.0);
    (start + delta * t.clamp(0.0, 1.0)).rem_euclid(360.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub offset: f32,
    pub value: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopDirection {
    Forward,
    Reverse,
    Alternate,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackKind {
    Tween {
        from: f32,
        to: f32,
        duration_ms: u64,
        easing: Easing,
    },
    Keyframes {
        keyframes: Vec<Keyframe>,
        duration_ms: u64,
        easing: Easing,
    },
    Loop {
        keyframes: Vec<Keyframe>,
        period_ms: u64,
        direction: LoopDirection,
        rest: f32,
    },
    WallSweep {
        anchor_clock_ms: u64,
        anchor_mono_ms: u64,
        period_ms: u64,
        from_deg: f32,
        span_deg: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackEvalContext {
    pub now_ms: u64,
    pub reduced_motion: bool,
    pub clock_discontinuity: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrackWindow {
    start_ms: u64,
    duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TweenSpan {
    from: f32,
    to: f32,
    window: TrackWindow,
    easing: Easing,
}

impl TrackEvalContext {
    fn progress(self, window: TrackWindow) -> Option<f32> {
        if self.reduced_motion || window.duration_ms == 0 {
            return None;
        }
        let elapsed = self.now_ms.saturating_sub(window.start_ms);
        (elapsed < window.duration_ms).then(|| elapsed as f32 / window.duration_ms as f32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackSample {
    pub value: f32,
    pub active: bool,
    pub completed: bool,
}

impl TrackSample {
    const fn settled(value: f32, completed: bool) -> Self {
        Self {
            value,
            active: false,
            completed,
        }
    }

    const fn running(value: f32) -> Self {
        Self {
            value,
            active: true,
            completed: false,
        }
    }
}

impl TrackKind {
    #[must_use]
    pub fn evaluate(&self, start_ms: u64, ctx: TrackEvalContext) -> TrackSample {
        match self {
            Self::Tween {
                from,
                to,
                duration_ms,
                easing,
            } => Self::eval_tween(
                TweenSpan {
                    from: *from,
                    to: *to,
                    window: TrackWindow {
                        start_ms,
                        duration_ms: *duration_ms,
                    },
                    easing: *easing,
                },
                ctx,
            ),
            Self::Keyframes {
                keyframes,
                duration_ms,
                easing,
            } => Self::eval_keyframes(
                keyframes,
                TrackWindow {
                    start_ms,
                    duration_ms: *duration_ms,
                },
                *easing,
                ctx,
            ),
            Self::Loop { .. } => self.eval_loop(start_ms, ctx),
            Self::WallSweep { .. } => self.eval_wall_sweep(ctx),
        }
    }

    fn eval_tween(span: TweenSpan, ctx: TrackEvalContext) -> TrackSample {
        let Some(raw) = ctx.progress(span.window) else {
            return TrackSample::settled(span.to, true);
        };
        let eased = span.easing.sample_geometry(raw);
        TrackSample::running(span.from + (span.to - span.from) * eased)
    }

    fn eval_keyframes(
        keyframes: &[Keyframe],
        window: TrackWindow,
        easing: Easing,
        ctx: TrackEvalContext,
    ) -> TrackSample {
        let end_value = keyframes.last().map_or(0.0, |k| k.value);
        if keyframes.len() < 2 {
            return TrackSample::settled(end_value, true);
        }
        let Some(raw) = ctx.progress(window) else {
            return TrackSample::settled(end_value, true);
        };
        TrackSample::running(sample_keyframes(keyframes, easing.sample_geometry(raw)))
    }

    fn eval_loop(&self, start_ms: u64, ctx: TrackEvalContext) -> TrackSample {
        let Self::Loop {
            keyframes,
            period_ms,
            direction,
            rest,
        } = self
        else {
            return TrackSample::settled(0.0, false);
        };
        let frozen = ctx.reduced_motion || *period_ms == 0;
        if frozen || keyframes.is_empty() {
            return TrackSample::settled(*rest, false);
        }
        let elapsed = ctx.now_ms.saturating_sub(start_ms);
        let cycle = elapsed / *period_ms;
        let raw = (elapsed % *period_ms) as f32 / *period_ms as f32;
        let phase = match direction {
            LoopDirection::Forward => raw,
            LoopDirection::Reverse => 1.0 - raw,
            LoopDirection::Alternate => {
                if cycle.is_multiple_of(2) {
                    raw
                } else {
                    1.0 - raw
                }
            }
        };
        TrackSample::running(sample_keyframes(keyframes, phase))
    }

    fn eval_wall_sweep(&self, ctx: TrackEvalContext) -> TrackSample {
        let Self::WallSweep {
            anchor_clock_ms,
            anchor_mono_ms,
            period_ms,
            from_deg,
            span_deg,
        } = self
        else {
            return TrackSample::settled(0.0, false);
        };
        if *period_ms == 0 {
            return TrackSample::settled(from_deg.rem_euclid(360.0), false);
        }
        let elapsed_mono = if ctx.clock_discontinuity {
            0
        } else {
            ctx.now_ms.saturating_sub(*anchor_mono_ms)
        };
        let phase =
            (anchor_clock_ms.wrapping_add(elapsed_mono) % *period_ms) as f32 / *period_ms as f32;
        TrackSample::running((from_deg + span_deg * phase).rem_euclid(360.0))
    }
}

fn sample_keyframes(keyframes: &[Keyframe], t: f32) -> f32 {
    if keyframes.len() == 1 {
        return keyframes[0].value;
    }
    let u = t.clamp(0.0, 1.0);
    if u <= keyframes[0].offset {
        return keyframes[0].value;
    }
    for pair in keyframes.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if u <= b.offset {
            let span = b.offset - a.offset;
            if span <= f32::EPSILON {
                return b.value;
            }
            return a.value + (b.value - a.value) * ((u - a.offset) / span);
        }
    }
    keyframes[keyframes.len() - 1].value
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PropertyKey {
    pub node_key: String,
    pub field: String,
}

impl PropertyKey {
    #[must_use]
    pub fn new(node_key: impl Into<String>, field: impl Into<String>) -> Self {
        Self {
            node_key: node_key.into(),
            field: field.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackConflictError {
    pub property: PropertyKey,
}

pub fn detect_track_conflicts(keys: &[PropertyKey]) -> Result<(), TrackConflictError> {
    let mut seen = BTreeSet::new();
    for key in keys {
        if !seen.insert(key) {
            return Err(TrackConflictError {
                property: key.clone(),
            });
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetargetConfig {
    pub duration_ms: u64,
    pub easing: Easing,
    pub reduced_motion: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetargetedTrack {
    pub from: f32,
    pub target: f32,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub easing: Easing,
}

impl RetargetedTrack {
    #[must_use]
    pub const fn new(initial: f32, now_ms: u64) -> Self {
        Self {
            from: initial,
            target: initial,
            start_ms: now_ms,
            duration_ms: 0,
            easing: Easing::Linear,
        }
    }

    #[must_use]
    pub fn sample(&self, ctx: TrackEvalContext) -> TrackSample {
        TrackKind::eval_tween(
            TweenSpan {
                from: self.from,
                to: self.target,
                window: TrackWindow {
                    start_ms: self.start_ms,
                    duration_ms: self.duration_ms,
                },
                easing: self.easing,
            },
            ctx,
        )
    }

    // Retargets from the current presentation sample only when target changes.
    pub fn retarget(&mut self, new_target: f32, now_ms: u64, cfg: RetargetConfig) -> bool {
        if (new_target - self.target).abs() <= 1e-6 {
            return false;
        }
        let current = self.sample(TrackEvalContext {
            now_ms,
            reduced_motion: cfg.reduced_motion,
            clock_discontinuity: false,
        });
        self.from = current.value;
        self.target = new_target;
        self.start_ms = now_ms;
        self.duration_ms = if cfg.reduced_motion {
            0
        } else {
            cfg.duration_ms
        };
        self.easing = cfg.easing;
        true
    }

    #[must_use]
    pub const fn deadline_ms(&self) -> u64 {
        self.start_ms.saturating_add(self.duration_ms)
    }
}
