// SPDX-License-Identifier: MIT

//! Late-latching VBlank-aligned DRM frame scheduling and adaptive render-margin estimation.
//!
//! Reduces worst-case input-to-photon latency on V-Synced composited frames by deferring frame
//! submission until `next_vblank - render_margin`, allowing late mouse/keyboard events and
//! freshly committed client buffers arriving earlier in the refresh period to fold into the
//! upcoming VBlank instead of waiting an extra full refresh interval.
//!
//! All timing and scheduling logic in this module is 100% pure, deterministic, Smithay-free Rust
//! (zero `unsafe`) so it can be exhaustively verified without physical DRM/KMS hardware.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use kylver_gpu::TearingPolicy;
use serde::{Deserialize, Serialize};
use tracing::warn;

/// System-wide layered `shell.toml` path searched first for `[compositor]` scheduling defaults.
const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";
/// Per-user `shell.toml` relative path under `$XDG_CONFIG_HOME` / `~/.config`.
const USER_SHELL_CONFIG_REL: &str = "kylver/shell.toml";
/// Per-user `kylver.toml` relative path under `$XDG_CONFIG_HOME` / `~/.config`.
const USER_COMPOSITOR_CONFIG_REL: &str = "kylver/kylver.toml";

/// Minimum permitted adaptive or user-configured render margin in microseconds (`0.5 ms`).
pub const MIN_RENDER_MARGIN_US: u32 = 500;
/// Maximum permitted adaptive or user-configured render margin in microseconds (`3.0 ms`).
pub const MAX_RENDER_MARGIN_US: u32 = 3_000;
/// Initial conservative render margin in microseconds before render samples are collected (`1.5 ms`).
pub const DEFAULT_INITIAL_RENDER_MARGIN_US: u32 = 1_500;
/// Baseline safety headroom in microseconds added on top of the CPU render EMA to cover GPU
/// execution and kernel wakeup jitter (`0.6 ms`).
pub const DEFAULT_SAFETY_HEADROOM_US: u32 = 600;
/// Headroom bump in microseconds applied immediately whenever a missed VBlank or render-margin
/// overrun is detected (`0.5 ms`).
pub const MISSED_VBLANK_HEADROOM_BUMP_US: u32 = 500;
/// Gradual safety-headroom decay step in microseconds after sustained clean VBlanks.
pub const CLEAN_VBLANK_DECAY_STEP_US: u32 = 50;
/// Number of consecutive clean V-Synced VBlanks required before decaying extra safety headroom
/// back toward [`DEFAULT_SAFETY_HEADROOM_US`].
pub const CLEAN_VBLANKS_BEFORE_DECAY: u32 = 60;
/// Maximum age of `last_vblank_at` before the VBlank phase anchor is treated as stale (protecting
/// against long-idle crystal/clock drift by rendering immediately to re-anchor on the next VBlank).
pub const MAX_PHASE_ANCHOR_AGE: Duration = Duration::from_secs(2);

/// Asymmetric EMA smoothing factor when a frame renders slower than the current EMA (fast rise).
const EMA_ALPHA_UP: f64 = 0.35;
/// Asymmetric EMA smoothing factor when a frame renders faster than the current EMA (smooth decay).
const EMA_ALPHA_DOWN: f64 = 0.10;

/// DRM frame submission scheduling mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameSchedulingMode {
    /// Render and queue KMS page flips immediately as soon as redraw work is ready and no VBlank
    /// is pending.
    Immediate,
    /// Defer V-Synced composited frame rendering until `next_vblank - render_margin` so late
    /// input events and client commits are folded into the upcoming VBlank (default).
    #[default]
    Adaptive,
}

impl FrameSchedulingMode {
    /// Returns the canonical lowercase configuration string (`"immediate"` or `"adaptive"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::Adaptive => "adaptive",
        }
    }
}

impl fmt::Display for FrameSchedulingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Compositor DRM frame scheduling configuration.
///
/// Supports layered TOML loading from `/usr/share/kylver/shell.toml`,
/// `$XDG_CONFIG_HOME/kylver/shell.toml`, and `$XDG_CONFIG_HOME/kylver/kylver.toml`, recognizing
/// both `[compositor]` tables and top-level keys (`frame_scheduling`, `render_margin_us`) with
/// backwards-compatible defaults when keys are omitted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameSchedulingConfig {
    /// Frame scheduling strategy (`"adaptive"` by default, or `"immediate"`).
    pub frame_scheduling: FrameSchedulingMode,
    /// Optional fixed render margin override in microseconds, clamped to
    /// [`MIN_RENDER_MARGIN_US`]..=[`MAX_RENDER_MARGIN_US`] (`500..=3000` µs).
    /// When `None`, the per-output rolling EMA + adaptive safety headroom is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_margin_us: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialFrameSchedulingConfig {
    frame_scheduling: Option<FrameSchedulingMode>,
    render_margin_us: Option<u32>,
}

impl PartialFrameSchedulingConfig {
    fn apply_onto(self, cfg: &mut FrameSchedulingConfig) {
        if let Some(mode) = self.frame_scheduling {
            cfg.frame_scheduling = mode;
        }
        if let Some(margin_us) = self.render_margin_us {
            cfg.render_margin_us = Some(FrameSchedulingConfig::clamp_render_margin_us(margin_us));
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FrameSchedulingEnvelope {
    frame_scheduling: Option<FrameSchedulingMode>,
    render_margin_us: Option<u32>,
    compositor: Option<PartialFrameSchedulingConfig>,
}

impl FrameSchedulingEnvelope {
    fn apply_onto(self, cfg: &mut FrameSchedulingConfig) {
        PartialFrameSchedulingConfig {
            frame_scheduling: self.frame_scheduling,
            render_margin_us: self.render_margin_us,
        }
        .apply_onto(cfg);
        if let Some(compositor) = self.compositor {
            compositor.apply_onto(cfg);
        }
    }
}

impl FrameSchedulingConfig {
    /// Clamps a raw microsecond render margin into
    /// [`MIN_RENDER_MARGIN_US`]..=[`MAX_RENDER_MARGIN_US`].
    #[must_use]
    pub const fn clamp_render_margin_us(margin_us: u32) -> u32 {
        if margin_us < MIN_RENDER_MARGIN_US {
            MIN_RENDER_MARGIN_US
        } else if margin_us > MAX_RENDER_MARGIN_US {
            MAX_RENDER_MARGIN_US
        } else {
            margin_us
        }
    }

    /// Returns a sanitized copy with any configured `render_margin_us` clamped to valid bounds.
    #[must_use]
    pub const fn sanitized(self) -> Self {
        Self {
            frame_scheduling: self.frame_scheduling,
            render_margin_us: match self.render_margin_us {
                Some(us) => Some(Self::clamp_render_margin_us(us)),
                None => None,
            },
        }
    }

    /// Merges optional explicit CLI or programmatic overrides on top of this configuration and
    /// clamps any resulting margin into valid bounds.
    #[must_use]
    pub const fn with_overrides(
        self,
        frame_scheduling: Option<FrameSchedulingMode>,
        render_margin_us: Option<u32>,
    ) -> Self {
        Self {
            frame_scheduling: match frame_scheduling {
                Some(mode) => mode,
                None => self.frame_scheduling,
            },
            render_margin_us: match render_margin_us {
                Some(us) => Some(us),
                None => self.render_margin_us,
            },
        }
        .sanitized()
    }

    /// Parses frame scheduling configuration from a TOML document.
    ///
    /// Accepts either top-level `frame_scheduling` / `render_margin_us` keys or a `[compositor]`
    /// section (`[compositor]` takes precedence when both are present). Omitted fields fall back
    /// to [`Self::default`], and out-of-range `render_margin_us` values are clamped cleanly.
    ///
    /// # Errors
    /// Returns [`toml::de::Error`] if `raw` is invalid TOML or contains mistyped scheduling keys.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: FrameSchedulingEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        env.apply_onto(&mut cfg);
        Ok(cfg.sanitized())
    }

    /// Loads frame scheduling configuration from a single `path`, returning [`Self::default`] when
    /// the file does not exist or cannot be parsed.
    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        Self::load_layered(&[path.to_path_buf()])
    }

    /// Loads frame scheduling configuration by merging each existing TOML layer in ascending
    /// precedence order (later layers override individual fields from earlier layers).
    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        for path in paths {
            let Ok(raw) = fs::read_to_string(path) else {
                continue;
            };
            match toml::from_str::<FrameSchedulingEnvelope>(&raw) {
                Ok(env) => env.apply_onto(&mut cfg),
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to parse compositor frame scheduling config layer; skipping"
                    );
                }
            }
        }
        cfg.sanitized()
    }

    /// Returns the ascending-precedence configuration layer paths searched by [`Self::load_default`].
    #[must_use]
    pub fn default_config_paths() -> Vec<PathBuf> {
        let mut layers = vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)];
        if let Some(cfg_dir) = user_config_root() {
            layers.push(cfg_dir.join(USER_SHELL_CONFIG_REL));
            layers.push(cfg_dir.join(USER_COMPOSITOR_CONFIG_REL));
        }
        layers
    }

    /// Returns the per-user configuration files (`shell.toml` and `kylver.toml`) watched for live
    /// hot-reload.
    #[must_use]
    pub fn user_watch_paths() -> Vec<PathBuf> {
        match user_config_root() {
            Some(cfg_dir) => vec![
                cfg_dir.join(USER_SHELL_CONFIG_REL),
                cfg_dir.join(USER_COMPOSITOR_CONFIG_REL),
            ],
            None => Vec::new(),
        }
    }

    /// Loads layered frame scheduling configuration from `/usr/share/kylver/shell.toml`,
    /// `$XDG_CONFIG_HOME/kylver/shell.toml`, and `$XDG_CONFIG_HOME/kylver/kylver.toml`.
    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&Self::default_config_paths())
    }
}

fn user_config_root() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config"))
}

/// Per-output render scheduling decision returned by [`OutputFrameScheduler::plan_render`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderScheduleDecision {
    /// Submit this output's frame immediately on the current event-loop turn.
    Immediate,
    /// Defer rendering this output until the specified monotonic instant (`next_vblank - margin`).
    WaitUntil(Instant),
}

/// Aggregated scheduling decision across all active outputs that currently have redraw work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiOutputSchedulePlan {
    /// No active output currently has unblocked redraw work.
    Idle,
    /// At least one output must render immediately on this turn.
    RenderNow,
    /// All outputs needing redraw are deferred; wake the event loop at the earliest deadline.
    WaitUntil(Instant),
}

/// Aggregates individual per-output [`RenderScheduleDecision`]s across a multi-monitor setup so
/// the earliest deadline wins and faster-refresh outputs are never starved by slower displays.
#[must_use]
pub fn aggregate_output_schedule(
    decisions: impl IntoIterator<Item = RenderScheduleDecision>,
) -> MultiOutputSchedulePlan {
    let mut earliest: Option<Instant> = None;
    for decision in decisions {
        match decision {
            RenderScheduleDecision::Immediate => return MultiOutputSchedulePlan::RenderNow,
            RenderScheduleDecision::WaitUntil(deadline) => {
                earliest = Some(earliest.map_or(deadline, |prev| prev.min(deadline)));
            }
        }
    }
    match earliest {
        Some(deadline) => MultiOutputSchedulePlan::WaitUntil(deadline),
        None => MultiOutputSchedulePlan::Idle,
    }
}

/// Runtime conditions that require bypassing late-latch delay and submitting immediately.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LateLatchBypassContext {
    /// Initial frame after startup, modeset, DPMS wake, or VT resume.
    pub first_frame: bool,
    /// Variable Refresh Rate (VRR / Adaptive-Sync) is currently active on this CRTC.
    pub vrr_enabled: bool,
    /// Direct Scanout with asynchronous tearing page-flips is active or eligible on this output.
    pub direct_scanout_tearing_active: bool,
    /// Session lock is waiting for an immediate secure locked frame on this output.
    pub session_lock_pending: bool,
}

impl LateLatchBypassContext {
    /// Returns `true` when this output must bypass late-latch delay and render immediately.
    #[must_use]
    pub const fn should_bypass(self) -> bool {
        self.first_frame
            || self.vrr_enabled
            || self.direct_scanout_tearing_active
            || self.session_lock_pending
    }
}

/// Evaluates whether an output is in (or eligible for) Direct Scanout with tearing/async
/// page-flips so late-latch deferral is bypassed for minimum latency.
#[must_use]
pub const fn is_direct_scanout_tearing_eligible(
    is_mirrored: bool,
    is_locked: bool,
    driver_supports_async_flip: bool,
    tearing_policy: TearingPolicy,
    has_direct_scanout_candidate: bool,
    candidate_wants_async_flip: bool,
    last_frame_was_async_direct_scanout: bool,
) -> bool {
    if is_mirrored || is_locked {
        return false;
    }
    if !driver_supports_async_flip {
        return false;
    }
    match tearing_policy {
        TearingPolicy::Off => false,
        TearingPolicy::Fullscreen => {
            last_frame_was_async_direct_scanout
                || (has_direct_scanout_candidate && candidate_wants_async_flip)
        }
        TearingPolicy::Always => {
            last_frame_was_async_direct_scanout || has_direct_scanout_candidate
        }
    }
}

/// Converts a hardware DRM VBlank clock timestamp (`vblank_ts`) and current presentation clock
/// reading (`clock_now`) into a monotonic [`Instant`] anchored at `now`.
///
/// When hardware VBlank metadata is unavailable or clock domains disagree (e.g. negative or
/// implausibly large age), safely falls back to `now`.
#[must_use]
pub fn vblank_instant_from_clock(
    now: Instant,
    vblank_ts: Duration,
    clock_now: Duration,
    has_hw_metadata: bool,
    frame_interval: Duration,
) -> Instant {
    if !has_hw_metadata || clock_now < vblank_ts {
        return now;
    }
    let age = clock_now.saturating_sub(vblank_ts);
    let max_reasonable_age = frame_interval.max(Duration::from_millis(20));
    if age > max_reasonable_age {
        return now;
    }
    now.checked_sub(age).unwrap_or(now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingSubmission {
    expected_vblank: Option<Instant>,
    non_vsync_or_vrr: bool,
}

struct FrameTiming {
    start: Instant,
    interval: Duration,
}

impl FrameTiming {
    fn overshot(&self, target: Instant) -> bool {
        target <= self.start && self.start.saturating_duration_since(target) < self.interval
    }
}

struct DeferredRender {
    render_at: Instant,
    vblank: Instant,
}

/// Per-output VBlank phase tracker and rolling EMA render-margin estimator for late-latching
/// DRM/KMS frame scheduling.
#[derive(Debug, Clone)]
pub struct OutputFrameScheduler {
    last_vblank_at: Option<Instant>,
    ema_render_us: f64,
    safety_headroom_us: u32,
    has_render_sample: bool,
    consecutive_clean_vblanks: u32,
    missed_vblanks: u64,
    deferred_target_vblank: Option<Instant>,
    pending_submission: Option<PendingSubmission>,
}

impl Default for OutputFrameScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputFrameScheduler {
    /// Creates a new [`OutputFrameScheduler`] with no VBlank anchor and a conservative initial
    /// render margin ([`DEFAULT_INITIAL_RENDER_MARGIN_US`]).
    #[must_use]
    pub const fn new() -> Self {
        let initial_ema =
            DEFAULT_INITIAL_RENDER_MARGIN_US.saturating_sub(DEFAULT_SAFETY_HEADROOM_US) as f64;
        Self {
            last_vblank_at: None,
            ema_render_us: initial_ema,
            safety_headroom_us: DEFAULT_SAFETY_HEADROOM_US,
            has_render_sample: false,
            consecutive_clean_vblanks: 0,
            missed_vblanks: 0,
            deferred_target_vblank: None,
            pending_submission: None,
        }
    }

    /// Returns the most recent recorded hardware VBlank monotonic timestamp, if anchored.
    #[must_use]
    pub const fn last_vblank_at(&self) -> Option<Instant> {
        self.last_vblank_at
    }

    /// Returns the current rolling EMA render duration estimate in microseconds.
    #[must_use]
    pub const fn ema_render_us(&self) -> f64 {
        self.ema_render_us
    }

    /// Returns the current dynamic safety headroom in microseconds.
    #[must_use]
    pub const fn safety_headroom_us(&self) -> u32 {
        self.safety_headroom_us
    }

    /// Returns the cumulative count of detected missed VBlanks on this output.
    #[must_use]
    pub const fn missed_vblanks(&self) -> u64 {
        self.missed_vblanks
    }

    /// Clears any recorded deferred target VBlank (e.g. when an output has no pending render work).
    pub fn clear_deferred_target(&mut self) {
        self.deferred_target_vblank = None;
    }

    /// Clears the VBlank phase anchor and any pending submission metadata (called after modeset,
    /// DPMS off/on, VT pause/resume, output disable/enable, or `GPU_LOST` recovery so the next
    /// frame submits immediately and re-anchors cleanly).
    pub fn reset_vblank_phase(&mut self) {
        self.last_vblank_at = None;
        self.deferred_target_vblank = None;
        self.pending_submission = None;
    }

    /// Computes the unclamped-to-refresh render margin in microseconds (either the clamped explicit
    /// `config.render_margin_us` override or `round(ema_render_us) + safety_headroom_us` clamped
    /// to [`MIN_RENDER_MARGIN_US`]..=[`MAX_RENDER_MARGIN_US`]).
    #[must_use]
    pub fn estimated_margin_us(&self, config: FrameSchedulingConfig) -> u32 {
        if let Some(override_us) = config.render_margin_us {
            return FrameSchedulingConfig::clamp_render_margin_us(override_us);
        }
        let ema_us = if self.ema_render_us.is_finite() && self.ema_render_us > 0.0 {
            let rounded = self.ema_render_us.round();
            if rounded >= f64::from(MAX_RENDER_MARGIN_US) {
                MAX_RENDER_MARGIN_US
            } else {
                rounded as u32
            }
        } else {
            0
        };
        FrameSchedulingConfig::clamp_render_margin_us(
            ema_us.saturating_add(self.safety_headroom_us),
        )
    }

    /// Computes the effective render margin [`Duration`], capped at `frame_interval` so
    /// `next_vblank - effective_margin` never underflows even on very high refresh-rate panels
    /// (e.g. 240–500 Hz).
    #[must_use]
    pub fn effective_margin(
        &self,
        frame_interval: Duration,
        config: FrameSchedulingConfig,
    ) -> Duration {
        let margin = Duration::from_micros(u64::from(self.estimated_margin_us(config)));
        margin.min(frame_interval)
    }

    /// Predicts the next upcoming hardware VBlank instant strictly after `now` by advancing
    /// `last_vblank_at` by integer multiples of `frame_interval`.
    ///
    /// Returns `None` when no VBlank anchor is known, `frame_interval` is zero, or the anchor is
    /// older than [`MAX_PHASE_ANCHOR_AGE`] (indicating long idle where immediate submission is
    /// safer than risking crystal-drift phase error).
    #[must_use]
    pub fn predict_next_vblank(&self, now: Instant, frame_interval: Duration) -> Option<Instant> {
        let last = self.last_vblank_at?;
        if frame_interval.is_zero() {
            return None;
        }
        if now < last {
            return Some(last);
        }
        let elapsed = now.saturating_duration_since(last);
        if elapsed > MAX_PHASE_ANCHOR_AGE {
            return None;
        }
        let interval_ns = frame_interval.as_nanos();
        if interval_ns == 0 {
            return None;
        }
        let completed_periods = elapsed.as_nanos() / interval_ns;
        let next_periods = completed_periods.saturating_add(1);
        let offset_ns = next_periods.saturating_mul(interval_ns);
        let offset = u64::try_from(offset_ns).ok().map(Duration::from_nanos)?;
        last.checked_add(offset)
    }

    /// Evaluates whether an output with pending redraw work should render immediately or defer
    /// until `next_vblank - render_margin`, recording the deferred target VBlank whenever
    /// [`RenderScheduleDecision::WaitUntil`] is returned so subsequent wakeup jitter past
    /// `target_render_at` is still recognized as a late-latched frame in
    /// [`Self::record_frame_submitted`].
    #[must_use]
    pub fn plan_render_tracked(
        &mut self,
        now: Instant,
        frame_interval: Duration,
        config: FrameSchedulingConfig,
        bypass_late_latch: bool,
    ) -> RenderScheduleDecision {
        let timing = FrameTiming {
            start: now,
            interval: frame_interval,
        };
        let Some(target) = self.deferred_render(timing, config, bypass_late_latch) else {
            return RenderScheduleDecision::Immediate;
        };
        self.deferred_target_vblank = Some(target.vblank);
        RenderScheduleDecision::WaitUntil(target.render_at)
    }

    /// Evaluates whether an output with pending redraw work should render immediately or defer
    /// until `next_vblank - render_margin`.
    #[must_use]
    pub fn plan_render(
        &self,
        now: Instant,
        frame_interval: Duration,
        config: FrameSchedulingConfig,
        bypass_late_latch: bool,
    ) -> RenderScheduleDecision {
        let timing = FrameTiming {
            start: now,
            interval: frame_interval,
        };
        match self.deferred_render(timing, config, bypass_late_latch) {
            Some(target) => RenderScheduleDecision::WaitUntil(target.render_at),
            None => RenderScheduleDecision::Immediate,
        }
    }

    fn deferred_render(
        &self,
        timing: FrameTiming,
        config: FrameSchedulingConfig,
        bypass_late_latch: bool,
    ) -> Option<DeferredRender> {
        if config.frame_scheduling == FrameSchedulingMode::Immediate || bypass_late_latch {
            return None;
        }
        if timing.interval.is_zero() {
            return None;
        }
        let vblank = self.predict_next_vblank(timing.start, timing.interval)?;
        let margin = self.effective_margin(timing.interval, config);
        let render_at = vblank.checked_sub(margin)?;
        (timing.start < render_at).then_some(DeferredRender { render_at, vblank })
    }

    /// Records a submitted KMS frame, updating the rolling render-time EMA, bumping headroom
    /// immediately on CPU deadline overrun in [`FrameSchedulingMode::Adaptive`], and storing the
    /// expected VBlank target for subsequent missed-VBlank detection in [`Self::on_vblank`].
    ///
    /// To prevent false positive-feedback headroom ratcheting when an idle output receives a fresh
    /// late commit inside `(target_render_at, next_vblank)` (or while running in
    /// [`FrameSchedulingMode::Immediate`]), `expected_vblank` is only armed when:
    /// - `config.frame_scheduling == FrameSchedulingMode::Adaptive` and `!non_vsync_or_vrr`, AND
    /// - either the scheduler previously deferred a render targeting that VBlank (catching timer
    ///   wakeup jitter past `target_render_at`), OR `next_vblank - render_started_at` was at least
    ///   the active `effective_margin`.
    ///
    /// When `was_direct_scanout` is `true`, downward EMA updates are skipped so near-zero-CPU
    /// direct-scanout frames do not deflate the composited render margin when returning to
    /// composited desktop rendering.
    pub fn record_frame_submitted(
        &mut self,
        render_started_at: Instant,
        submitted_at: Instant,
        frame_interval: Duration,
        config: FrameSchedulingConfig,
        non_vsync_or_vrr: bool,
        was_direct_scanout: bool,
    ) {
        let pre_submit_margin = self.effective_margin(frame_interval, config);
        let deferred_vblank = self.deferred_target_vblank.take();

        let render_dur = submitted_at.saturating_duration_since(render_started_at);
        let raw_sample_us = (render_dur.as_nanos() as f64) / 1_000.0;
        self.update_render_ema(raw_sample_us, was_direct_scanout);
        if config.frame_scheduling == FrameSchedulingMode::Adaptive {
            self.account_for_cpu_overrun(raw_sample_us);
        }

        let expected_vblank =
            if config.frame_scheduling != FrameSchedulingMode::Adaptive || non_vsync_or_vrr {
                None
            } else {
                let timing = FrameTiming {
                    start: render_started_at,
                    interval: frame_interval,
                };
                self.expected_vblank(timing, deferred_vblank, pre_submit_margin)
            };
        self.pending_submission = Some(PendingSubmission {
            expected_vblank,
            non_vsync_or_vrr,
        });
    }

    fn update_render_ema(&mut self, raw_sample_us: f64, was_direct_scanout: bool) {
        let sample = raw_sample_us.min(f64::from(MAX_RENDER_MARGIN_US) * 4.0);
        if was_direct_scanout {
            // Only genuine spikes should affect the composited margin on zero-copy flips.
            if sample > self.ema_render_us {
                self.blend_render_sample(sample, EMA_ALPHA_UP);
            }
            return;
        }
        if !self.has_render_sample {
            self.ema_render_us = sample.min(f64::from(MAX_RENDER_MARGIN_US));
            self.has_render_sample = true;
            return;
        }
        let alpha = if sample > self.ema_render_us {
            EMA_ALPHA_UP
        } else {
            EMA_ALPHA_DOWN
        };
        self.blend_render_sample(sample, alpha);
    }

    fn blend_render_sample(&mut self, sample: f64, alpha: f64) {
        self.ema_render_us = (self.ema_render_us + alpha * (sample - self.ema_render_us))
            .clamp(0.0, f64::from(MAX_RENDER_MARGIN_US));
    }

    fn account_for_cpu_overrun(&mut self, raw_sample_us: f64) {
        let margin = self.estimated_margin_us(FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Adaptive,
            render_margin_us: None,
        });
        if raw_sample_us > f64::from(margin) {
            self.ema_render_us = self
                .ema_render_us
                .max(raw_sample_us.min(f64::from(MAX_RENDER_MARGIN_US)));
            self.bump_headroom();
            self.consecutive_clean_vblanks = 0;
        }
    }

    fn bump_headroom(&mut self) {
        self.safety_headroom_us = self
            .safety_headroom_us
            .saturating_add(MISSED_VBLANK_HEADROOM_BUMP_US)
            .min(MAX_RENDER_MARGIN_US);
    }

    fn expected_vblank(
        &self,
        timing: FrameTiming,
        deferred: Option<Instant>,
        margin: Duration,
    ) -> Option<Instant> {
        if timing.interval.is_zero() {
            return None;
        }
        // Preserve a deferred deadline missed due to timer wakeup jitter.
        if deferred.is_some_and(|target| timing.overshot(target)) {
            return deferred;
        }
        let next = self.predict_next_vblank(timing.start, timing.interval)?;
        let was_deferred = deferred == Some(next);
        let full_margin = next.saturating_duration_since(timing.start) >= margin;
        (was_deferred || full_margin).then_some(next)
    }

    /// Updates VBlank phase tracking upon receiving `DrmEvent::VBlank`.
    ///
    /// Returns `true` if a fixed-refresh V-Synced frame missed its predicted VBlank deadline
    /// (`vblank_at > expected_vblank + frame_interval / 2`), in which case `safety_headroom_us`
    /// is bumped immediately to prevent recurring frame drops.
    pub fn on_vblank(&mut self, vblank_at: Instant, frame_interval: Duration) -> bool {
        self.deferred_target_vblank = None;
        let missed = self
            .take_expected_vblank(frame_interval)
            .is_some_and(|expected| self.account_for_vblank(vblank_at, expected, frame_interval));
        self.last_vblank_at = Some(vblank_at);
        missed
    }

    fn take_expected_vblank(&mut self, interval: Duration) -> Option<Instant> {
        let pending = self.pending_submission.take()?;
        if pending.non_vsync_or_vrr || interval.is_zero() {
            return None;
        }
        pending.expected_vblank
    }

    fn account_for_vblank(
        &mut self,
        actual: Instant,
        expected: Instant,
        interval: Duration,
    ) -> bool {
        let lateness = actual.saturating_duration_since(expected);
        if lateness > interval / 2 {
            self.missed_vblanks = self.missed_vblanks.saturating_add(1);
            self.consecutive_clean_vblanks = 0;
            self.bump_headroom();
            return true;
        }
        self.record_clean_vblank();
        false
    }

    fn record_clean_vblank(&mut self) {
        self.consecutive_clean_vblanks = self.consecutive_clean_vblanks.saturating_add(1);
        if self.consecutive_clean_vblanks < CLEAN_VBLANKS_BEFORE_DECAY {
            return;
        }
        self.consecutive_clean_vblanks = 0;
        if self.safety_headroom_us > DEFAULT_SAFETY_HEADROOM_US {
            self.safety_headroom_us = self
                .safety_headroom_us
                .saturating_sub(CLEAN_VBLANK_DECAY_STEP_US)
                .max(DEFAULT_SAFETY_HEADROOM_US);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::mode_frame_interval;

    #[test]
    fn immediate_mode_always_returns_immediate_even_with_vblank_anchor() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000);
        let mut sched = OutputFrameScheduler::new();
        assert!(!sched.on_vblank(t0, interval_144));

        let cfg = FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Immediate,
            render_margin_us: Some(2_000),
        };
        assert_eq!(
            sched.plan_render(t0 + Duration::from_micros(100), interval_144, cfg, false),
            RenderScheduleDecision::Immediate
        );
        assert_eq!(
            sched.plan_render(t0 + Duration::from_millis(2), interval_144, cfg, false),
            RenderScheduleDecision::Immediate
        );
    }

    #[test]
    fn adaptive_mode_delays_early_redraws_and_triggers_at_target_render_at() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000); // 6_944_444 ns
        let mut sched = OutputFrameScheduler::new();
        sched.on_vblank(t0, interval_144);

        let cfg = FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Adaptive,
            render_margin_us: Some(1_200),
        };
        let expected_target = t0 + interval_144 - Duration::from_micros(1_200);

        let plan = |now| sched.plan_render(now, interval_144, cfg, false);
        let wait = RenderScheduleDecision::WaitUntil(expected_target);
        assert_eq!(plan(t0 + Duration::from_millis(1)), wait);
        assert_eq!(plan(expected_target - Duration::from_micros(1)), wait);

        for due in [
            expected_target,
            expected_target + Duration::from_micros(500),
        ] {
            assert_eq!(plan(due), RenderScheduleDecision::Immediate);
        }
    }

    #[test]
    fn bypasses_on_initial_frame_missing_anchor_vrr_tearing_and_session_lock() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000);
        let cfg = FrameSchedulingConfig::default();

        // Missing last_vblank_at -> immediate.
        let mut sched = OutputFrameScheduler::new();
        assert_eq!(sched.last_vblank_at(), None);
        assert_eq!(
            sched.plan_render(t0, interval_144, cfg, false),
            RenderScheduleDecision::Immediate
        );

        // Anchor VBlank, then verify bypass conditions.
        sched.on_vblank(t0, interval_144);
        let early = t0 + Duration::from_millis(1);
        assert!(matches!(
            sched.plan_render(early, interval_144, cfg, false),
            RenderScheduleDecision::WaitUntil(_)
        ));
        assert_eq!(
            sched.plan_render(early, interval_144, cfg, true),
            RenderScheduleDecision::Immediate
        );

        assert_bypass_contexts();
        assert_tearing_policies();

        // Resetting VBlank phase (e.g. after modeset / DPMS wake) clears anchor -> immediate.
        sched.reset_vblank_phase();
        assert_eq!(sched.last_vblank_at(), None);
        assert_eq!(
            sched.plan_render(early, interval_144, cfg, false),
            RenderScheduleDecision::Immediate
        );
    }

    fn assert_bypass_contexts() {
        let normal = LateLatchBypassContext::default();
        for context in [
            LateLatchBypassContext {
                first_frame: true,
                ..normal
            },
            LateLatchBypassContext {
                vrr_enabled: true,
                ..normal
            },
            LateLatchBypassContext {
                direct_scanout_tearing_active: true,
                ..normal
            },
            LateLatchBypassContext {
                session_lock_pending: true,
                ..normal
            },
        ] {
            assert!(context.should_bypass(), "{context:?}");
        }
        assert!(!normal.should_bypass());
    }

    fn assert_tearing_policies() {
        for (policy, wants_async, last_async, expected) in [
            (TearingPolicy::Off, true, true, false),
            (TearingPolicy::Fullscreen, true, false, true),
            (TearingPolicy::Fullscreen, false, false, false),
            (TearingPolicy::Always, false, false, true),
        ] {
            assert_eq!(
                is_direct_scanout_tearing_eligible(
                    false,
                    false,
                    true,
                    policy,
                    true,
                    wants_async,
                    last_async
                ),
                expected
            );
        }
        // Mirroring, lock and missing driver support each veto even the Always policy.
        for (mirrored, locked, supported) in [
            (true, false, true),
            (false, true, true),
            (false, false, false),
        ] {
            assert!(!is_direct_scanout_tearing_eligible(
                mirrored,
                locked,
                supported,
                TearingPolicy::Always,
                true,
                true,
                true
            ));
        }
    }

    #[test]
    fn phase_advances_across_short_idle_and_reanchors_after_stale_idle() {
        let t0 = Instant::now();
        let interval_60 = mode_frame_interval(60_000); // 16_666_666 ns
        let mut sched = OutputFrameScheduler::new();
        sched.on_vblank(t0, interval_60);

        let cfg = FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Adaptive,
            render_margin_us: Some(1_500),
        };

        // Idle for 3 full refresh periods + 2 ms into period 4 -> aligns cleanly to period 4 VBlank.
        let idle_wake = t0 + interval_60 * 3 + Duration::from_millis(2);
        let expected_vblank = t0 + interval_60 * 4;
        assert_eq!(
            sched.predict_next_vblank(idle_wake, interval_60),
            Some(expected_vblank)
        );
        assert_eq!(
            sched.plan_render(idle_wake, interval_60, cfg, false),
            RenderScheduleDecision::WaitUntil(expected_vblank - Duration::from_micros(1_500))
        );

        // Idle for longer than MAX_PHASE_ANCHOR_AGE (> 2s) -> stale anchor -> render immediately!
        let stale_wake = t0 + MAX_PHASE_ANCHOR_AGE + Duration::from_millis(10);
        assert_eq!(sched.predict_next_vblank(stale_wake, interval_60), None);
        assert_eq!(
            sched.plan_render(stale_wake, interval_60, cfg, false),
            RenderScheduleDecision::Immediate
        );
    }

    #[test]
    fn handles_high_refresh_rates_without_underflow_across_60_144_240_360_hz() {
        let t0 = Instant::now();
        for refresh_mhz in [60_000_u32, 144_000, 240_000, 360_000, 500_000] {
            let interval = mode_frame_interval(refresh_mhz);
            let mut sched = OutputFrameScheduler::new();
            sched.on_vblank(t0, interval);

            // Even with MAX_RENDER_MARGIN_US (3000 us) on 360 Hz (2777 us) or 500 Hz (2000 us),
            // effective_margin caps cleanly at frame_interval and never panics or underflows.
            let max_cfg = FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Adaptive,
                render_margin_us: Some(MAX_RENDER_MARGIN_US),
            };
            let eff = sched.effective_margin(interval, max_cfg);
            assert!(eff <= interval, "margin exceeded interval at {refresh_mhz}");

            let decision =
                sched.plan_render(t0 + Duration::from_micros(50), interval, max_cfg, false);
            if Duration::from_micros(u64::from(MAX_RENDER_MARGIN_US)) >= interval {
                assert_eq!(
                    decision,
                    RenderScheduleDecision::Immediate,
                    "margin >= frame_interval must render immediately at {refresh_mhz}"
                );
            } else {
                assert_eq!(
                    decision,
                    RenderScheduleDecision::WaitUntil(
                        t0 + interval - Duration::from_micros(u64::from(MAX_RENDER_MARGIN_US))
                    )
                );
            }

            // With a 1000 us margin on 360 Hz (2777 us), late-latching still defers cleanly!
            let tight_cfg = FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Adaptive,
                render_margin_us: Some(1_000),
            };
            let early = t0 + Duration::from_micros(200);
            assert_eq!(
                sched.plan_render(early, interval, tight_cfg, false),
                RenderScheduleDecision::WaitUntil(t0 + interval - Duration::from_micros(1_000))
            );
        }
    }

    #[test]
    fn ema_converges_clamps_to_bounds_and_bumps_headroom_on_missed_vblank() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000);
        let cfg = FrameSchedulingConfig::default();
        let mut sched = OutputFrameScheduler::new();

        // Initial conservative margin is DEFAULT_INITIAL_RENDER_MARGIN_US (1500 us).
        assert_eq!(
            sched.estimated_margin_us(cfg),
            DEFAULT_INITIAL_RENDER_MARGIN_US
        );
        sched.on_vblank(t0, interval_144);

        // Feed fast 200 us composited frames -> EMA converges toward 200 us, margin settles around
        // 200 + 600 = 800 us (within 500..=3000 us).
        let mut cur = t0;
        for _ in 0..40 {
            let start = cur + Duration::from_millis(5);
            let end = start + Duration::from_micros(200);
            sched.record_frame_submitted(start, end, interval_144, cfg, false, false);
            cur += interval_144;
            assert!(!sched.on_vblank(cur, interval_144));
        }
        let fast_margin = sched.estimated_margin_us(cfg);
        assert!(
            (MIN_RENDER_MARGIN_US..=900).contains(&fast_margin),
            "expected fast margin in 500..=900 us, got {fast_margin}"
        );

        // Simulate a missed VBlank (GPU in_fence finished late -> VBlank arrived 1 extra period late).
        let start = cur + Duration::from_millis(5);
        let end = start + Duration::from_micros(250);
        sched.record_frame_submitted(start, end, interval_144, cfg, false, false);
        let missed_vblank_time = cur + interval_144 * 2;
        let missed = sched.on_vblank(missed_vblank_time, interval_144);
        assert!(
            missed,
            "late VBlank by 1 full period must be detected as a missed VBlank"
        );
        assert_eq!(sched.missed_vblanks(), 1);
        assert_eq!(
            sched.safety_headroom_us(),
            DEFAULT_SAFETY_HEADROOM_US + MISSED_VBLANK_HEADROOM_BUMP_US
        );
        let bumped_margin = sched.estimated_margin_us(cfg);
        assert!(
            bumped_margin >= fast_margin + MISSED_VBLANK_HEADROOM_BUMP_US,
            "missed VBlank must promptly increase render margin"
        );

        // Sustained clean VBlanks slowly decay extra headroom back toward DEFAULT_SAFETY_HEADROOM_US.
        let bumped_headroom = sched.safety_headroom_us();
        let mut clean_t = missed_vblank_time;
        for _ in 0..CLEAN_VBLANKS_BEFORE_DECAY {
            let s = clean_t + Duration::from_millis(4);
            let e = s + Duration::from_micros(200);
            sched.record_frame_submitted(s, e, interval_144, cfg, false, false);
            clean_t += interval_144;
            assert!(!sched.on_vblank(clean_t, interval_144));
        }
        assert_eq!(
            sched.safety_headroom_us(),
            bumped_headroom - CLEAN_VBLANK_DECAY_STEP_US
        );

        // Severe CPU render spike (e.g. 5000 us) clamps cleanly at MAX_RENDER_MARGIN_US (3000 us).
        let spike_start = clean_t + Duration::from_millis(1);
        let spike_end = spike_start + Duration::from_micros(5_000);
        sched.record_frame_submitted(spike_start, spike_end, interval_144, cfg, false, false);
        assert_eq!(sched.estimated_margin_us(cfg), MAX_RENDER_MARGIN_US);

        // Very tiny frames (0 us) with minimum headroom still clamp at MIN_RENDER_MARGIN_US (500 us).
        let mut tiny = OutputFrameScheduler::new();
        tiny.safety_headroom_us = 100;
        tiny.ema_render_us = 50.0;
        assert_eq!(tiny.estimated_margin_us(cfg), MIN_RENDER_MARGIN_US);

        assert_margin_overrides(&sched);
    }

    fn assert_margin_overrides(sched: &OutputFrameScheduler) {
        for (requested, expected) in [
            (100, MIN_RENDER_MARGIN_US),
            (1_100, 1_100),
            (9_999, MAX_RENDER_MARGIN_US),
        ] {
            let config = FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Adaptive,
                render_margin_us: Some(requested),
            };
            assert_eq!(sched.estimated_margin_us(config), expected);
        }
    }

    #[test]
    fn vrr_and_async_flips_do_not_trigger_false_missed_vblank_bumps() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000);
        let cfg = FrameSchedulingConfig::default();
        let mut sched = OutputFrameScheduler::new();
        sched.on_vblank(t0, interval_144);

        let initial_headroom = sched.safety_headroom_us();
        let start = t0 + Duration::from_millis(2);
        let end = start + Duration::from_micros(300);
        sched.record_frame_submitted(start, end, interval_144, cfg, true, true);

        // VRR frame completes 22 ms later (45 Hz LFC): must NOT count as missed VBlank!
        assert!(!sched.on_vblank(t0 + Duration::from_millis(22), interval_144));
        assert_eq!(sched.missed_vblanks(), 0);
        assert_eq!(sched.safety_headroom_us(), initial_headroom);
    }

    #[test]
    fn direct_scanout_cheap_frames_do_not_deflate_composited_ema() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000);
        let cfg = FrameSchedulingConfig::default();
        let mut sched = OutputFrameScheduler::new();
        sched.on_vblank(t0, interval_144);

        // Establish a ~1200 us composited render EMA.
        let mut cur = t0;
        for _ in 0..25 {
            let s = cur + Duration::from_millis(4);
            let e = s + Duration::from_micros(1_200);
            sched.record_frame_submitted(s, e, interval_144, cfg, false, false);
            cur += interval_144;
            sched.on_vblank(cur, interval_144);
        }
        let composited_ema = sched.ema_render_us();
        assert!(composited_ema > 1_100.0);

        // Run 30 ultra-cheap 50 us Direct Scanout frames; composited EMA must remain intact!
        for _ in 0..30 {
            let s = cur + Duration::from_millis(4);
            let e = s + Duration::from_micros(50);
            sched.record_frame_submitted(s, e, interval_144, cfg, false, true);
            cur += interval_144;
            sched.on_vblank(cur, interval_144);
        }
        assert!(
            (sched.ema_render_us() - composited_ema).abs() < 1e-6,
            "direct scanout frames must not deflate composited EMA"
        );
    }

    #[test]
    fn multi_output_mixed_refresh_picks_earliest_deadline_without_starving_faster_display() {
        let t0 = Instant::now();
        let interval_60 = mode_frame_interval(60_000); // ~16.67 ms
        let interval_144 = mode_frame_interval(144_000); // ~6.94 ms
        let cfg = FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Adaptive,
            render_margin_us: Some(1_000),
        };

        let mut slow_60 = OutputFrameScheduler::new();
        let mut fast_144 = OutputFrameScheduler::new();
        slow_60.on_vblank(t0, interval_60);
        fast_144.on_vblank(t0, interval_144);

        let now = t0 + Duration::from_millis(1);
        let d_60 = slow_60.plan_render(now, interval_60, cfg, false);
        let d_144 = fast_144.plan_render(now, interval_144, cfg, false);

        let expected_144_deadline = t0 + interval_144 - Duration::from_micros(1_000);
        assert_eq!(
            aggregate_output_schedule([d_60, d_144]),
            MultiOutputSchedulePlan::WaitUntil(expected_144_deadline)
        );

        // When 144 Hz becomes due (at ~5.94 ms), slow 60 Hz still waits (~15.67 ms), and the
        // aggregate plan MUST trigger RenderNow immediately for the 144 Hz display!
        let at_144_due = expected_144_deadline;
        let d_60_later = slow_60.plan_render(at_144_due, interval_60, cfg, false);
        let d_144_later = fast_144.plan_render(at_144_due, interval_144, cfg, false);
        assert!(matches!(d_60_later, RenderScheduleDecision::WaitUntil(_)));
        assert_eq!(d_144_later, RenderScheduleDecision::Immediate);
        assert_eq!(
            aggregate_output_schedule([d_60_later, d_144_later]),
            MultiOutputSchedulePlan::RenderNow
        );
    }

    #[test]
    fn no_outputs_needing_work_is_idle() {
        assert_eq!(
            aggregate_output_schedule(std::iter::empty()),
            MultiOutputSchedulePlan::Idle
        );
    }

    #[test]
    fn vblank_instant_from_clock_reconstructs_hw_timestamp_and_guards_skew() {
        let now = Instant::now();
        let interval = mode_frame_interval(144_000);

        // Hardware VBlank occurred 350 us before `now`.
        let clock_now = Duration::from_secs(100) + Duration::from_micros(350);
        let vblank_ts = Duration::from_secs(100);
        let anchored = vblank_instant_from_clock(now, vblank_ts, clock_now, true, interval);
        assert_eq!(
            now.saturating_duration_since(anchored),
            Duration::from_micros(350)
        );

        // Missing metadata, a future timestamp and a stale timestamp all fall back to now.
        for (timestamp, clock, has_metadata) in [
            (vblank_ts, clock_now, false),
            (clock_now + Duration::from_millis(5), clock_now, true),
            (Duration::from_secs(1), Duration::from_secs(100), true),
        ] {
            assert_eq!(
                vblank_instant_from_clock(now, timestamp, clock, has_metadata, interval),
                now
            );
        }
    }

    #[test]
    fn config_serde_roundtrip_backwards_compat_clamping_and_layering() {
        // Empty / legacy config without scheduling keys defaults to Adaptive + None.
        let legacy = FrameSchedulingConfig::from_toml_str(
            r#"
[bar]
position = "top"
[stash]
enable_freeze = true
"#,
        )
        .expect("parse legacy config");
        assert_eq!(legacy, FrameSchedulingConfig::default());
        assert_eq!(legacy.frame_scheduling, FrameSchedulingMode::Adaptive);
        assert_eq!(legacy.render_margin_us, None);

        // [compositor] section parses and clamps out-of-range render_margin_us.
        let clamped_low = FrameSchedulingConfig::from_toml_str(
            r#"
[compositor]
frame_scheduling = "immediate"
render_margin_us = 120
"#,
        )
        .expect("parse [compositor] low margin");
        assert_eq!(
            clamped_low,
            FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Immediate,
                render_margin_us: Some(MIN_RENDER_MARGIN_US),
            }
        );

        let clamped_high = FrameSchedulingConfig::from_toml_str(
            r#"
frame_scheduling = "adaptive"
render_margin_us = 99999
"#,
        )
        .expect("parse top-level high margin");
        assert_eq!(
            clamped_high,
            FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Adaptive,
                render_margin_us: Some(MAX_RENDER_MARGIN_US),
            }
        );
    }

    #[test]
    fn scheduling_config_round_trips_toml_and_json() {
        let custom = FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Immediate,
            render_margin_us: Some(1_250),
        };
        let toml_str = toml::to_string(&custom).expect("serialize toml");
        let from_toml: FrameSchedulingConfig = toml::from_str(&toml_str).expect("deserialize toml");
        assert_eq!(from_toml, custom);

        let json_str = serde_json::to_string(&custom).expect("serialize json");
        let from_json: FrameSchedulingConfig =
            serde_json::from_str(&json_str).expect("deserialize json");
        assert_eq!(from_json, custom);
    }

    #[test]
    fn scheduling_config_layers_system_user_and_programmatic_overrides() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_shell = dir.path().join("sys-shell.toml");
        let user_kylver = dir.path().join("kylver.toml");
        fs::write(
            &sys_shell,
            "[compositor]\nframe_scheduling = \"immediate\"\nrender_margin_us = 1800\n",
        )
        .expect("write sys shell.toml");
        fs::write(&user_kylver, "render_margin_us = 950\n").expect("write user kylver.toml");

        let layered = FrameSchedulingConfig::load_layered(&[sys_shell, user_kylver]);
        assert_eq!(
            layered,
            FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Immediate,
                render_margin_us: Some(950),
            }
        );

        // CLI / programmatic overrides merge cleanly and clamp bounds.
        let overridden = layered.with_overrides(Some(FrameSchedulingMode::Adaptive), Some(200));
        assert_eq!(
            overridden,
            FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Adaptive,
                render_margin_us: Some(MIN_RENDER_MARGIN_US),
            }
        );
    }

    #[test]
    fn late_arriving_non_deferred_commits_and_immediate_mode_do_not_ratchet_headroom() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000); // ~6944 us
        let adaptive_cfg = FrameSchedulingConfig::default();
        let mut sched = OutputFrameScheduler::new();
        sched.on_vblank(t0, interval_144);

        let initial_headroom = sched.safety_headroom_us();

        // Repeatedly simulate an idle output receiving a fresh late commit inside
        // `(target_render_at, next_vblank)` (only 400 us before VBlank, < 1500 us margin).
        // `plan_render_tracked` returns Immediate without deferring, KMS flips on the following
        // VBlank, and safety headroom must NOT ratchet upward!
        let mut anchor = t0;
        for _ in 0..20 {
            let next_vblank = anchor + interval_144;
            let late_arrival = next_vblank - Duration::from_micros(400);
            assert_eq!(
                sched.plan_render_tracked(late_arrival, interval_144, adaptive_cfg, false),
                RenderScheduleDecision::Immediate
            );
            sched.record_frame_submitted(
                late_arrival,
                late_arrival + Duration::from_micros(300),
                interval_144,
                adaptive_cfg,
                false,
                false,
            );
            let presented_vblank = anchor + interval_144 * 2;
            assert!(
                !sched.on_vblank(presented_vblank, interval_144),
                "non-deferred late commit must not count as a missed VBlank"
            );
            anchor = presented_vblank;
        }
        assert_eq!(sched.missed_vblanks(), 0);
        assert_eq!(sched.safety_headroom_us(), initial_headroom);

        // Immediate mode must likewise never bump headroom or count missed VBlanks.
        let imm_cfg = FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Immediate,
            render_margin_us: None,
        };
        let imm_start = anchor + Duration::from_millis(2);
        assert_eq!(
            sched.plan_render_tracked(imm_start, interval_144, imm_cfg, false),
            RenderScheduleDecision::Immediate
        );
        sched.record_frame_submitted(
            imm_start,
            imm_start + Duration::from_micros(2_500),
            interval_144,
            imm_cfg,
            false,
            false,
        );
        assert!(!sched.on_vblank(anchor + interval_144 * 2, interval_144));
        assert_eq!(sched.missed_vblanks(), 0);
        assert_eq!(sched.safety_headroom_us(), initial_headroom);
    }

    #[test]
    fn deferred_frames_catching_wakeup_jitter_past_target_or_vblank_still_bump_headroom() {
        let t0 = Instant::now();
        let interval_144 = mode_frame_interval(144_000);
        let cfg = FrameSchedulingConfig::default();
        let mut sched = OutputFrameScheduler::new();
        sched.on_vblank(t0, interval_144);

        let initial_headroom = sched.safety_headroom_us();
        let next_vblank = t0 + interval_144;
        let expected_target = next_vblank - sched.effective_margin(interval_144, cfg);

        // Case 1: Deferred early in period, then timer wakes with +400 us jitter past
        // `target_render_at` (inside `(target_render_at, next_vblank)`), and frame misses
        // `next_vblank`. Must STILL detect the miss and bump headroom!
        assert_eq!(
            sched.plan_render_tracked(t0 + Duration::from_millis(1), interval_144, cfg, false),
            RenderScheduleDecision::WaitUntil(expected_target)
        );
        let jittered_start = expected_target + Duration::from_micros(400);
        assert_eq!(
            sched.plan_render_tracked(jittered_start, interval_144, cfg, false),
            RenderScheduleDecision::Immediate
        );
        sched.record_frame_submitted(
            jittered_start,
            jittered_start + Duration::from_micros(300),
            interval_144,
            cfg,
            false,
            false,
        );
        let missed_vblank_1 = t0 + interval_144 * 2;
        assert!(
            sched.on_vblank(missed_vblank_1, interval_144),
            "deferred frame with wakeup jitter past target_render_at must detect missed VBlank"
        );
        assert_eq!(sched.missed_vblanks(), 1);
        assert_eq!(
            sched.safety_headroom_us(),
            initial_headroom + MISSED_VBLANK_HEADROOM_BUMP_US
        );

        // Case 2: Deferred early in period, then severe scheduler stall delays wakeup slightly
        // past `next_vblank` itself (`dv <= render_started_at`). Must ALSO detect the miss!
        let next_vblank_2 = missed_vblank_1 + interval_144;
        let expected_target_2 = next_vblank_2 - sched.effective_margin(interval_144, cfg);
        assert_eq!(
            sched.plan_render_tracked(
                missed_vblank_1 + Duration::from_millis(1),
                interval_144,
                cfg,
                false
            ),
            RenderScheduleDecision::WaitUntil(expected_target_2)
        );
        let stalled_start = next_vblank_2 + Duration::from_micros(250);
        sched.record_frame_submitted(
            stalled_start,
            stalled_start + Duration::from_micros(200),
            interval_144,
            cfg,
            false,
            false,
        );
        let missed_vblank_2 = missed_vblank_1 + interval_144 * 2;
        assert!(
            sched.on_vblank(missed_vblank_2, interval_144),
            "deferred frame that overshot target VBlank due to wakeup stall must detect miss"
        );
        assert_eq!(sched.missed_vblanks(), 2);
        assert_eq!(
            sched.safety_headroom_us(),
            initial_headroom + MISSED_VBLANK_HEADROOM_BUMP_US * 2
        );
    }
}
