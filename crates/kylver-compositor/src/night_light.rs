//! Compositor Night Light scheduler, persisted `night_light.toml` configuration store, smooth
//! toggle ramp, and hardware DRM CRTC CTM -> GPU shader failover arbiter.
//!
//! This module wraps the pure schedule & solar ephemeris evaluator in
//! [`kylver_core::night_light`] with:
//! - Atomic persistence to `$XDG_CONFIG_HOME/kylver/night_light.toml` (or
//!   `~/.config/kylver/night_light.toml`) plus an isolated [`NightLightManager::in_memory`] mode.
//! - Smooth half-cosine ease-in/out toggle ramping (`6500K <-> target_k` over `1200 ms`) so
//!   toggling Night Light warms or cools the screen smoothly without a single-frame snap.
//! - Adaptive tick cadence (`1 s` during active twilight transitions, `30 s` idle cadence outside
//!   transitions, and `None` when disabled or settled in manual mode — zero busy polling).
//! - Local UTC offset resolution via [`chrono::Local::now`].
//! - [`apply_output_color_plan`] bridging [`crate::gamma_control::ColorControlArbiter`] and
//!   [`crate::ctm::DrmCtmController`] with seamless one-time-logged failover to GPU shader CTM on
//!   runtime DRM driver rejection.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    f64::consts::PI,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use chrono::{Local, Utc};
use kylver_core::{
    DEFAULT_DAY_TEMP_K, MAX_NIGHT_LIGHT_TEMP_K, MIN_NIGHT_LIGHT_TEMP_K, NightLightConfig,
    NightLightEvaluation, NightLightMode, OutputId, clamp_kelvin, evaluate_night_light_kelvin,
};
use kylver_protocol::ipc::{NightLightCommand, NightLightSnapshot};
use smithay::reexports::drm::control::{Device as ControlDevice, crtc};
use tracing::{debug, warn};

use crate::{
    ctm::{ColorTransformMatrix, DrmCtmController},
    gamma_control::{OutputColorPlan, resolve_output_color_policy},
};

/// Default relative path under `$XDG_CONFIG_HOME` / `~/.config`.
const NIGHT_LIGHT_CONFIG_REL: &str = "kylver/night_light.toml";

/// Duration of the smooth ease-in/out color temperature ramp when toggling or changing Night Light.
pub const TOGGLE_RAMP_DURATION: Duration = Duration::from_millis(1200);

/// Schedule evaluation cadence during active sunrise/sunset twilight transitions (`1 s`).
pub const ACTIVE_TRANSITION_CADENCE: Duration = Duration::from_secs(1);

/// Schedule evaluation cadence outside active transitions (`30 s` — zero busy polling).
pub const IDLE_CADENCE: Duration = Duration::from_secs(30);

/// Frame wakeup interval while a short `1200 ms` interactive toggle ramp is animating (~60 Hz).
pub const TOGGLE_RAMP_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Maximum supported twilight transition duration in minutes (12 hours).
pub const MAX_TRANSITION_MINS: u16 = 720;

/// Default schedule start time when switching to `schedule` mode without an explicit `--start`
/// (`21:00` = 1260 minutes since local midnight).
const DEFAULT_SCHEDULE_START_MINUTE: u16 = 21 * 60;

/// Default schedule end time when switching to `schedule` mode without an explicit `--end`
/// (`07:00` = 420 minutes since local midnight).
const DEFAULT_SCHEDULE_END_MINUTE: u16 = 7 * 60;

/// Returns the current local timezone offset from UTC in seconds (positive east of Greenwich).
#[must_use]
pub fn local_utc_offset_secs() -> i32 {
    Local::now().offset().local_minus_utc()
}

/// Returns the current UTC Unix timestamp in seconds.
#[must_use]
pub fn current_unix_secs() -> i64 {
    Utc::now().timestamp()
}

/// Smooth half-cosine ease-in/out curve mapping `[0.0, 1.0] -> [0.0, 1.0]`.
#[must_use]
fn ease_in_out_cosine(t: f64) -> f64 {
    let u = t.clamp(0.0, 1.0);
    0.5 * (1.0 - (PI * u).cos())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToggleRamp {
    from_kelvin: u32,
    to_kelvin: u32,
    started_at: Instant,
    duration: Duration,
}

impl ToggleRamp {
    fn sample_kelvin(&self, now: Instant) -> (u32, bool) {
        let elapsed = now.saturating_duration_since(self.started_at);
        if self.duration.is_zero() || elapsed >= self.duration {
            return (clamp_kelvin(self.to_kelvin), true);
        }
        let t = elapsed.as_secs_f64() / self.duration.as_secs_f64();
        let eased = ease_in_out_cosine(t);
        let from = f64::from(self.from_kelvin);
        let to = f64::from(self.to_kelvin);
        let interp = (from + (to - from) * eased).round();
        let clamped = interp.clamp(
            f64::from(MIN_NIGHT_LIGHT_TEMP_K),
            f64::from(MAX_NIGHT_LIGHT_TEMP_K),
        );
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped is finite and bounded within MIN_NIGHT_LIGHT_TEMP_K..=MAX_NIGHT_LIGHT_TEMP_K"
        )]
        let kelvin = clamp_kelvin(clamped as u32);
        (kelvin, false)
    }

    fn remaining(&self, now: Instant) -> Duration {
        self.duration
            .saturating_sub(now.saturating_duration_since(self.started_at))
    }
}

/// Effective result of executing an [`OutputColorPlan`] against a DRM CRTC's
/// [`DrmCtmController`], including seamless runtime failover to GPU shader CTM on driver
/// rejection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppliedOutputColorPlan {
    /// Final per-output color pipeline plan (updating `shader_ctm` and `has_ctm_color_override` if
    /// hardware CTM was unsupported or rejected at runtime).
    pub plan: OutputColorPlan,
    /// `true` if a non-identity hardware DRM CRTC `"CTM"` blob is currently active on the CRTC.
    pub hardware_ctm_active: bool,
    /// `true` if hardware CTM was attempted and rejected (or unavailable at apply time), causing
    /// seamless fallback to GPU shader CTM.
    pub failed_over_to_shader: bool,
}

/// Arbitrates Gamma ↔ Night Light color policy for a DRM output and applies it to `ctm_ctrl`,
/// seamlessly failing over to GPU shader CTM if the DRM driver rejects the CTM blob at runtime.
///
/// Contract:
/// - When `gamma_owner_active == true`: clears hardware CRTC `"CTM"` back to bypass identity (`0`),
///   keeps `shader_ctm = None` and `has_ctm_color_override = false` so external
///   `zwlr_gamma_control_v1` clients (`wlsunset`, `gammastep`, `colord`) have uncorrupted control.
/// - When neutral (`6500 K`): clears hardware `"CTM"` to identity, `shader_ctm = None`,
///   `has_ctm_color_override = false`.
/// - When Night Light is active and `ctm_ctrl.supported()` is `true`: calls
///   [`DrmCtmController::apply_kelvin`].
///   - `Ok(true)`: keeps `shader_ctm = None` and `has_ctm_color_override = false` (preserving
///     zero-copy fullscreen Direct Scanout!).
///   - `Ok(false)` or `Err(err)`: logs once via `hw_ctm_failure_logged` and seamlessly falls back
///     to `shader_ctm = Some(ColorTransformMatrix::from_kelvin(night_light_kelvin))` with
///     `has_ctm_color_override = true`.
/// - When `ctm_ctrl.supported()` is `false`: selects GPU shader CTM directly with zero DRM ioctls.
pub fn apply_output_color_plan(
    drm: &impl ControlDevice,
    crtc: crtc::Handle,
    ctm_ctrl: &mut DrmCtmController,
    output_id: OutputId,
    gamma_owner_active: bool,
    night_light_kelvin: u32,
    hw_ctm_failure_logged: &mut bool,
) -> AppliedOutputColorPlan {
    let mut plan = resolve_output_color_policy(
        output_id,
        gamma_owner_active,
        night_light_kelvin,
        ctm_ctrl.supported(),
    );

    if gamma_owner_active {
        match ctm_ctrl.apply_matrix(drm, crtc, ColorTransformMatrix::IDENTITY) {
            Ok(_) => {
                *hw_ctm_failure_logged = false;
            }
            Err(err) => {
                if !*hw_ctm_failure_logged {
                    warn!(
                        ?output_id,
                        ?crtc,
                        error = %err,
                        "failed to clear DRM CRTC CTM to identity while yielding to zwlr_gamma_control_v1"
                    );
                    *hw_ctm_failure_logged = true;
                }
            }
        }
        return AppliedOutputColorPlan {
            plan,
            hardware_ctm_active: false,
            failed_over_to_shader: false,
        };
    }

    if plan.ctm_matrix.is_identity() && plan.shader_ctm.is_none() {
        match ctm_ctrl.apply_matrix(drm, crtc, ColorTransformMatrix::IDENTITY) {
            Ok(_) => {
                *hw_ctm_failure_logged = false;
            }
            Err(err) => {
                if !*hw_ctm_failure_logged {
                    warn!(
                        ?output_id,
                        ?crtc,
                        error = %err,
                        "failed to clear DRM CRTC CTM back to identity"
                    );
                    *hw_ctm_failure_logged = true;
                }
            }
        }
        return AppliedOutputColorPlan {
            plan,
            hardware_ctm_active: false,
            failed_over_to_shader: false,
        };
    }

    if plan.shader_ctm.is_none() {
        match ctm_ctrl.apply_kelvin(drm, crtc, night_light_kelvin) {
            Ok(true) => {
                *hw_ctm_failure_logged = false;
                return AppliedOutputColorPlan {
                    plan,
                    hardware_ctm_active: ctm_ctrl.is_active(),
                    failed_over_to_shader: false,
                };
            }
            Ok(false) => {
                if !*hw_ctm_failure_logged {
                    warn!(
                        ?output_id,
                        ?crtc,
                        kelvin = night_light_kelvin,
                        "DRM CRTC hardware CTM unavailable at apply time; falling back to GPU shader CTM"
                    );
                    *hw_ctm_failure_logged = true;
                }
                plan.ctm_matrix = ColorTransformMatrix::IDENTITY;
                plan.shader_ctm = Some(ColorTransformMatrix::from_kelvin(night_light_kelvin));
                plan.has_ctm_color_override = true;
                return AppliedOutputColorPlan {
                    plan,
                    hardware_ctm_active: false,
                    failed_over_to_shader: true,
                };
            }
            Err(err) => {
                if !*hw_ctm_failure_logged {
                    warn!(
                        ?output_id,
                        ?crtc,
                        kelvin = night_light_kelvin,
                        error = %err,
                        "DRM CRTC hardware CTM rejected by driver; falling back to GPU shader CTM"
                    );
                    *hw_ctm_failure_logged = true;
                }
                if ctm_ctrl.is_active() {
                    let _ = ctm_ctrl.apply_matrix(drm, crtc, ColorTransformMatrix::IDENTITY);
                }
                plan.ctm_matrix = ColorTransformMatrix::IDENTITY;
                plan.shader_ctm = Some(ColorTransformMatrix::from_kelvin(night_light_kelvin));
                plan.has_ctm_color_override = true;
                return AppliedOutputColorPlan {
                    plan,
                    hardware_ctm_active: false,
                    failed_over_to_shader: true,
                };
            }
        }
    }

    AppliedOutputColorPlan {
        plan,
        hardware_ctm_active: false,
        failed_over_to_shader: false,
    }
}

/// Compositor Night Light manager owning persisted `night_light.toml` configuration, cached
/// [`NightLightEvaluation`], smooth `1200 ms` ease-in/out toggle ramp, and adaptive tick cadence.
#[derive(Debug, Clone)]
pub struct NightLightManager {
    path: Option<PathBuf>,
    config: NightLightConfig,
    last_schedule: (u16, u16),
    last_solar: Option<(f64, f64)>,
    evaluation: NightLightEvaluation,
    effective_kelvin: u32,
    toggle_ramp: Option<ToggleRamp>,
    last_eval_at: Instant,
    hardware_ctm_active: bool,
}

impl Default for NightLightManager {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl NightLightManager {
    /// Resolves the canonical user config path (`$XDG_CONFIG_HOME/kylver/night_light.toml` or
    /// `~/.config/kylver/night_light.toml`).
    #[must_use]
    pub fn default_config_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join(NIGHT_LIGHT_CONFIG_REL));
        }
        std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join(NIGHT_LIGHT_CONFIG_REL)
        })
    }

    /// Loads Night Light configuration from [`Self::default_config_path`], tolerating a missing or
    /// malformed file cleanly.
    #[must_use]
    pub fn load_default() -> Self {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(path),
            None => Self::in_memory(),
        }
    }

    /// Loads Night Light configuration from an explicit file path (enabling atomic persistence on
    /// future mutations).
    #[must_use]
    pub fn load_from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let config = match fs::read_to_string(&path) {
            Ok(raw) => match toml::from_str::<NightLightConfig>(&raw) {
                Ok(parsed) => parsed.clamped(),
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to parse night_light.toml; using default Night Light config"
                    );
                    NightLightConfig::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => NightLightConfig::default(),
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read night_light.toml; using default Night Light config"
                );
                NightLightConfig::default()
            }
        };
        Self::from_config_at(
            config,
            Some(path),
            Instant::now(),
            current_unix_secs(),
            local_utc_offset_secs(),
        )
    }

    /// Creates an in-memory-only manager with default disabled configuration (used in isolated
    /// tests so host `~/.config/kylver/night_light.toml` is never read or modified).
    #[must_use]
    pub fn in_memory() -> Self {
        Self::from_config_at(
            NightLightConfig::default(),
            None,
            Instant::now(),
            current_unix_secs(),
            local_utc_offset_secs(),
        )
    }

    /// Creates a [`NightLightManager`] from an explicit configuration, optional persistence path,
    /// and deterministic clock inputs (without starting an initial toggle ramp).
    #[must_use]
    pub fn from_config_at(
        config: NightLightConfig,
        path: Option<PathBuf>,
        now: Instant,
        unix_secs: i64,
        utc_offset_secs: i32,
    ) -> Self {
        let config = config.clamped();
        let last_schedule = match config.mode {
            NightLightMode::Schedule {
                start_minute,
                end_minute,
            } => (start_minute, end_minute),
            _ => (DEFAULT_SCHEDULE_START_MINUTE, DEFAULT_SCHEDULE_END_MINUTE),
        };
        let last_solar = match config.mode {
            NightLightMode::AutoSolar {
                latitude_deg,
                longitude_deg,
            } => Some((latitude_deg, longitude_deg)),
            _ => None,
        };
        let evaluation = evaluate_night_light_kelvin(&config, unix_secs, utc_offset_secs);
        Self {
            path,
            config,
            last_schedule,
            last_solar,
            effective_kelvin: evaluation.effective_kelvin,
            evaluation,
            toggle_ramp: None,
            last_eval_at: now,
            hardware_ctm_active: false,
        }
    }

    /// Returns the backing `night_light.toml` file path, if configured.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the current sanitized [`NightLightConfig`].
    #[must_use]
    pub const fn config(&self) -> NightLightConfig {
        self.config
    }

    /// Returns the latest cached [`NightLightEvaluation`].
    #[must_use]
    pub const fn evaluation(&self) -> NightLightEvaluation {
        self.evaluation
    }

    /// Returns the live effective color temperature in Kelvin, including any active smooth toggle
    /// ease-in/out ramp (`1700..=6500`).
    #[must_use]
    pub const fn effective_kelvin(&self) -> u32 {
        self.effective_kelvin
    }

    /// Returns `true` if a `1200 ms` smooth toggle ramp is currently animating.
    #[must_use]
    pub const fn is_toggle_ramping(&self) -> bool {
        self.toggle_ramp.is_some()
    }

    /// Returns `true` if the current schedule/solar evaluation is mid-twilight transition
    /// (`0.0 < progress < 1.0`).
    #[must_use]
    pub fn is_in_schedule_transition(&self) -> bool {
        self.evaluation.progress > 0.0 && self.evaluation.progress < 1.0
    }

    /// Returns the adaptive schedule tick cadence (`1 s` during active transition or toggle ramp,
    /// `30 s` idle cadence outside transitions).
    #[must_use]
    pub fn tick_cadence(&self) -> Duration {
        if self.is_toggle_ramping() || self.is_in_schedule_transition() {
            ACTIVE_TRANSITION_CADENCE
        } else {
            IDLE_CADENCE
        }
    }

    /// Computes the next wakeup delay for event loops (`None` when Night Light is disabled or
    /// settled in constant `Manual` mode — zero busy polling).
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        if let Some(ramp) = self.toggle_ramp {
            let remaining = ramp.remaining(now);
            return Some(TOGGLE_RAMP_FRAME_INTERVAL.min(remaining));
        }

        if !self.config.enabled
            || matches!(
                self.config.mode,
                NightLightMode::Off | NightLightMode::Manual
            )
        {
            return None;
        }

        let cadence = self.tick_cadence();
        let elapsed = now.saturating_duration_since(self.last_eval_at);
        Some(cadence.saturating_sub(elapsed))
    }

    /// Records whether hardware DRM CRTC CTM offload is currently active on at least one output.
    ///
    /// Returns `true` if the reported flag changed.
    pub fn set_hardware_ctm_active(&mut self, active: bool) -> bool {
        if self.hardware_ctm_active == active {
            return false;
        }
        self.hardware_ctm_active = active;
        true
    }

    /// Returns `true` if hardware DRM CRTC CTM offload is currently reported active.
    #[must_use]
    pub const fn hardware_ctm_active(&self) -> bool {
        self.hardware_ctm_active
    }

    /// Builds a serializable [`NightLightSnapshot`] for `CompositorSnapshot` and `kylverctl`.
    #[must_use]
    pub fn snapshot(&self, yielded_outputs: Vec<String>) -> NightLightSnapshot {
        NightLightSnapshot {
            enabled: self.config.enabled,
            active: self.evaluation.active,
            mode: self.config.mode.as_str().to_owned(),
            effective_kelvin: self.effective_kelvin,
            target_night_kelvin: self.config.night_temp_k,
            hardware_ctm_active: self.hardware_ctm_active,
            yielded_outputs,
            next_transition_unix: self.evaluation.next_transition_unix,
        }
    }

    /// Atomically persists [`Self::config`] to disk using a temporary sibling file + `rename` when
    /// a backing path is configured.
    ///
    /// # Errors
    /// Returns an I/O or TOML serialization error if creating parent directories, serializing,
    /// writing the temp file, or renaming fails.
    pub fn save(&self) -> anyhow::Result<()> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(&self.config)?;
        let tmp_name = format!(
            ".{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("night_light.toml"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, serialized)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    /// Advances the active toggle ramp and adaptive schedule evaluator using the system clock.
    ///
    /// Returns `true` if the live effective Kelvin or evaluation metadata changed.
    pub fn tick(&mut self) -> bool {
        self.tick_at(Instant::now(), current_unix_secs(), local_utc_offset_secs())
    }

    /// Deterministic clock-injected variant of [`Self::tick`].
    ///
    /// Returns `true` if `effective_kelvin`, `evaluation.active`, or
    /// `evaluation.next_transition_unix` changed.
    pub fn tick_at(&mut self, now: Instant, unix_secs: i64, utc_offset_secs: i32) -> bool {
        let prev_kelvin = self.effective_kelvin;
        let prev_active = self.evaluation.active;
        let prev_next = self.evaluation.next_transition_unix;

        let mut ramp_completed = false;
        if let Some(ramp) = self.toggle_ramp {
            let (sampled, done) = ramp.sample_kelvin(now);
            self.effective_kelvin = sampled;
            if done {
                self.toggle_ramp = None;
                ramp_completed = true;
            }
        }

        let needs_schedule_eval = matches!(
            self.config.mode,
            NightLightMode::Schedule { .. } | NightLightMode::AutoSolar { .. }
        ) && self.config.enabled
            && (ramp_completed
                || now.saturating_duration_since(self.last_eval_at) >= self.tick_cadence());

        if needs_schedule_eval {
            let eval = evaluate_night_light_kelvin(&self.config, unix_secs, utc_offset_secs);
            self.evaluation = eval;
            self.last_eval_at = now;
            if let Some(ref mut ramp) = self.toggle_ramp {
                ramp.to_kelvin = eval.effective_kelvin;
            } else {
                self.effective_kelvin = eval.effective_kelvin;
            }
        }

        self.effective_kelvin != prev_kelvin
            || self.evaluation.active != prev_active
            || self.evaluation.next_transition_unix != prev_next
    }

    /// Executes a [`NightLightCommand`] received over control IPC (`kylverctl night-light ...`),
    /// starting a smooth `1200 ms` toggle ramp and atomically persisting `night_light.toml` on
    /// mutations.
    ///
    /// Returns `Ok(true)` if state mutated, `Ok(false)` for read-only [`NightLightCommand::Get`].
    ///
    /// # Errors
    /// Returns a human-readable validation error if parameters are out of range or incomplete.
    pub fn apply_command(&mut self, command: NightLightCommand) -> Result<bool, String> {
        self.apply_command_at(
            command,
            Instant::now(),
            current_unix_secs(),
            local_utc_offset_secs(),
        )
    }

    /// Deterministic clock-injected variant of [`Self::apply_command`].
    ///
    /// # Errors
    /// Returns a human-readable validation error if parameters are out of range or incomplete.
    pub fn apply_command_at(
        &mut self,
        command: NightLightCommand,
        now: Instant,
        unix_secs: i64,
        utc_offset_secs: i32,
    ) -> Result<bool, String> {
        match command {
            NightLightCommand::Get => Ok(false),
            NightLightCommand::On => {
                let mut next = self.config;
                next.enabled = true;
                if matches!(next.mode, NightLightMode::Off) {
                    next.mode = NightLightMode::Manual;
                }
                self.commit_config_change(next, now, unix_secs, utc_offset_secs);
                Ok(true)
            }
            NightLightCommand::Off => {
                let mut next = self.config;
                next.enabled = false;
                self.commit_config_change(next, now, unix_secs, utc_offset_secs);
                Ok(true)
            }
            NightLightCommand::Toggle => {
                let currently_on =
                    self.config.enabled && !matches!(self.config.mode, NightLightMode::Off);
                let mut next = self.config;
                if currently_on {
                    next.enabled = false;
                } else {
                    next.enabled = true;
                    if matches!(next.mode, NightLightMode::Off) {
                        next.mode = NightLightMode::Manual;
                    }
                }
                self.commit_config_change(next, now, unix_secs, utc_offset_secs);
                Ok(true)
            }
            NightLightCommand::Set {
                temperature_k,
                mode,
                start_minute,
                end_minute,
                latitude_deg,
                longitude_deg,
                transition_mins,
            } => {
                let next = self.validate_and_build_set_config(
                    temperature_k,
                    mode.as_deref(),
                    start_minute,
                    end_minute,
                    latitude_deg,
                    longitude_deg,
                    transition_mins,
                )?;
                self.commit_config_change(next, now, unix_secs, utc_offset_secs);
                Ok(true)
            }
        }
    }

    /// Applies a `kylver_shell_manager_v1.set_night_light(enabled, temperature_k, mode)` protocol
    /// update from `kylver-shell`, starting a smooth `1200 ms` toggle ramp and atomically
    /// persisting `night_light.toml`.
    pub fn apply_shell_set(&mut self, enabled: bool, temperature_k: u32, mode: &str) {
        self.apply_shell_set_at(
            enabled,
            temperature_k,
            mode,
            Instant::now(),
            current_unix_secs(),
            local_utc_offset_secs(),
        );
    }

    /// Deterministic clock-injected variant of [`Self::apply_shell_set`].
    pub fn apply_shell_set_at(
        &mut self,
        enabled: bool,
        temperature_k: u32,
        mode: &str,
        now: Instant,
        unix_secs: i64,
        utc_offset_secs: i32,
    ) {
        let mut next = self.config;
        if temperature_k != 0 {
            next.night_temp_k = clamp_kelvin(temperature_k);
        }

        let trimmed_mode = mode.trim();
        let mut forced_off = false;
        if !trimmed_mode.is_empty() {
            match trimmed_mode.to_ascii_lowercase().as_str() {
                "off" => {
                    next.mode = NightLightMode::Off;
                    forced_off = true;
                }
                "manual" => {
                    next.mode = NightLightMode::Manual;
                }
                "schedule" => {
                    let (start_minute, end_minute) = match self.config.mode {
                        NightLightMode::Schedule {
                            start_minute,
                            end_minute,
                        } => (start_minute, end_minute),
                        _ => self.last_schedule,
                    };
                    next.mode = NightLightMode::Schedule {
                        start_minute,
                        end_minute,
                    };
                }
                "auto-solar" | "solar" => {
                    let (latitude_deg, longitude_deg) = match self.config.mode {
                        NightLightMode::AutoSolar {
                            latitude_deg,
                            longitude_deg,
                        } => (latitude_deg, longitude_deg),
                        _ => self.last_solar.unwrap_or((0.0, 0.0)),
                    };
                    next.mode = NightLightMode::AutoSolar {
                        latitude_deg,
                        longitude_deg,
                    };
                }
                other => {
                    warn!(
                        mode = other,
                        "ignoring unrecognized Night Light mode from kylver_shell_manager_v1"
                    );
                }
            }
        }

        next.enabled = if forced_off { false } else { enabled };
        if next.enabled && matches!(next.mode, NightLightMode::Off) {
            next.mode = NightLightMode::Manual;
        }

        self.commit_config_change(next, now, unix_secs, utc_offset_secs);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the seven optional patch fields of NightLightCommand::Set"
    )]
    fn validate_and_build_set_config(
        &self,
        temperature_k: Option<u32>,
        mode: Option<&str>,
        start_minute: Option<u16>,
        end_minute: Option<u16>,
        latitude_deg: Option<f64>,
        longitude_deg: Option<f64>,
        transition_mins: Option<u16>,
    ) -> Result<NightLightConfig, String> {
        let mut next = self.config;

        if let Some(temp) = temperature_k {
            if !(MIN_NIGHT_LIGHT_TEMP_K..=MAX_NIGHT_LIGHT_TEMP_K).contains(&temp) {
                return Err(format!(
                    "temperature {temp}K out of range (expected {MIN_NIGHT_LIGHT_TEMP_K}..={MAX_NIGHT_LIGHT_TEMP_K})"
                ));
            }
            next.night_temp_k = temp;
        }

        if let Some(mins) = transition_mins {
            if mins > MAX_TRANSITION_MINS {
                return Err(format!(
                    "transition duration {mins} minutes exceeds maximum ({MAX_TRANSITION_MINS})"
                ));
            }
            next.transition_mins = mins;
        }

        if let Some(start) = start_minute
            && start >= 1440
        {
            return Err(format!(
                "schedule start minute {start} out of range (expected 0..1440)"
            ));
        }
        if let Some(end) = end_minute
            && end >= 1440
        {
            return Err(format!(
                "schedule end minute {end} out of range (expected 0..1440)"
            ));
        }
        if let Some(lat) = latitude_deg
            && (!lat.is_finite() || !(-90.0..=90.0).contains(&lat))
        {
            return Err(format!(
                "latitude {lat} out of range (expected -90.0..=90.0)"
            ));
        }
        if let Some(lon) = longitude_deg
            && (!lon.is_finite() || !(-180.0..=180.0).contains(&lon))
        {
            return Err(format!(
                "longitude {lon} out of range (expected -180.0..=180.0)"
            ));
        }

        let explicit_mode = mode.map(str::trim).filter(|s| !s.is_empty());
        let has_schedule_args = start_minute.is_some() || end_minute.is_some();
        let has_solar_args = latitude_deg.is_some() || longitude_deg.is_some();

        if has_schedule_args && has_solar_args {
            return Err(
                "cannot combine schedule (--start/--end) and solar (--lat/--lon) options"
                    .to_owned(),
            );
        }

        if let Some(mode_str) = explicit_mode {
            match mode_str.to_ascii_lowercase().as_str() {
                "off" => {
                    next.mode = NightLightMode::Off;
                    next.enabled = false;
                }
                "manual" => {
                    next.mode = NightLightMode::Manual;
                    next.enabled = true;
                }
                "schedule" => {
                    let (cur_start, cur_end) = match self.config.mode {
                        NightLightMode::Schedule {
                            start_minute: s,
                            end_minute: e,
                        } => (s, e),
                        _ => self.last_schedule,
                    };
                    next.mode = NightLightMode::Schedule {
                        start_minute: start_minute.unwrap_or(cur_start),
                        end_minute: end_minute.unwrap_or(cur_end),
                    };
                    next.enabled = true;
                }
                "auto-solar" | "solar" => {
                    let existing = match self.config.mode {
                        NightLightMode::AutoSolar {
                            latitude_deg: lat,
                            longitude_deg: lon,
                        } => Some((lat, lon)),
                        _ => self.last_solar,
                    };
                    let (lat, lon) = match (latitude_deg, longitude_deg, existing) {
                        (Some(lat), Some(lon), _) => (lat, lon),
                        (Some(lat), None, Some((_, lon))) => (lat, lon),
                        (None, Some(lon), Some((lat, _))) => (lat, lon),
                        (None, None, Some((lat, lon))) => (lat, lon),
                        _ => {
                            return Err(
                                "auto-solar mode requires both --lat and --lon coordinates"
                                    .to_owned(),
                            );
                        }
                    };
                    next.mode = NightLightMode::AutoSolar {
                        latitude_deg: lat,
                        longitude_deg: lon,
                    };
                    next.enabled = true;
                }
                other => {
                    return Err(format!(
                        "invalid night-light mode `{other}` (expected off, manual, schedule, or solar)"
                    ));
                }
            }
        } else if has_schedule_args {
            let (cur_start, cur_end) = match self.config.mode {
                NightLightMode::Schedule {
                    start_minute: s,
                    end_minute: e,
                } => (s, e),
                _ => self.last_schedule,
            };
            next.mode = NightLightMode::Schedule {
                start_minute: start_minute.unwrap_or(cur_start),
                end_minute: end_minute.unwrap_or(cur_end),
            };
        } else if has_solar_args {
            let existing = match self.config.mode {
                NightLightMode::AutoSolar {
                    latitude_deg: lat,
                    longitude_deg: lon,
                } => Some((lat, lon)),
                _ => self.last_solar,
            };
            let (lat, lon) = match (latitude_deg, longitude_deg, existing) {
                (Some(lat), Some(lon), _) => (lat, lon),
                (Some(lat), None, Some((_, lon))) => (lat, lon),
                (None, Some(lon), Some((lat, _))) => (lat, lon),
                _ => {
                    return Err(
                        "both --lat and --lon are required when setting solar coordinates for the first time"
                            .to_owned(),
                    );
                }
            };
            next.mode = NightLightMode::AutoSolar {
                latitude_deg: lat,
                longitude_deg: lon,
            };
        }

        Ok(next.clamped())
    }

    fn commit_config_change(
        &mut self,
        next: NightLightConfig,
        now: Instant,
        unix_secs: i64,
        utc_offset_secs: i32,
    ) {
        // Sample any active ramp at `now` first so rapid re-toggles reverse smoothly from the
        // exact instantaneous color temperature without a single-frame snap.
        if let Some(ramp) = self.toggle_ramp {
            let (sampled, _) = ramp.sample_kelvin(now);
            self.effective_kelvin = sampled;
        }
        let from_kelvin = self.effective_kelvin;

        self.config = next.clamped();
        match self.config.mode {
            NightLightMode::Schedule {
                start_minute,
                end_minute,
            } => {
                self.last_schedule = (start_minute, end_minute);
            }
            NightLightMode::AutoSolar {
                latitude_deg,
                longitude_deg,
            } => {
                self.last_solar = Some((latitude_deg, longitude_deg));
            }
            NightLightMode::Off | NightLightMode::Manual => {}
        }

        let eval = evaluate_night_light_kelvin(&self.config, unix_secs, utc_offset_secs);
        self.evaluation = eval;
        self.last_eval_at = now;

        let to_kelvin = eval.effective_kelvin;
        if from_kelvin != to_kelvin {
            self.toggle_ramp = Some(ToggleRamp {
                from_kelvin,
                to_kelvin,
                started_at: now,
                duration: TOGGLE_RAMP_DURATION,
            });
        } else {
            self.toggle_ramp = None;
            self.effective_kelvin = to_kelvin;
        }

        if let Err(err) = self.save() {
            warn!(error = %err, "failed to persist night_light.toml");
        } else {
            debug!(
                enabled = self.config.enabled,
                mode = self.config.mode.as_str(),
                target_k = self.config.night_temp_k,
                from_kelvin,
                to_kelvin,
                "updated compositor Night Light configuration"
            );
        }
    }
}

/// Ensures default daytime temperature matches neutral D65 white point (`6500K`).
const _: () = assert!(DEFAULT_DAY_TEMP_K == crate::ctm::NEUTRAL_TEMPERATURE_K);

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::HashSet,
        fs::File,
        io,
        num::NonZeroU32,
        os::{
            fd::{AsFd, BorrowedFd},
            unix::net::UnixStream,
        },
        sync::Arc,
        time::{Duration, Instant},
    };

    use kylver_core::{NightLightConfig, NightLightMode, OutputId, Size};
    use kylver_protocol::{
        ipc::{
            CompositorSnapshot, ControlRequest, ControlResponse, NightLightCommand,
            NightLightSnapshot, send_request,
        },
        wayland::client::kylver_shell_manager_v1::{
            Event as ClientManagerEvent, KylverShellManagerV1,
        },
    };
    use smithay::reexports::{
        drm::{
            Device as BasicDrmDevice,
            control::{Device as ControlDevice, ResourceHandle, crtc, property},
        },
        wayland_server::Display,
    };
    use tempfile::TempDir;
    use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_registry};

    use super::{
        ACTIVE_TRANSITION_CADENCE, IDLE_CADENCE, NightLightManager, TOGGLE_RAMP_DURATION,
        apply_output_color_plan,
    };
    use crate::{
        ctm::{ColorTransformMatrix, DrmCtmController},
        gamma_control::GammaLutPolicy,
        ipc::IpcServer,
        state::{ClientState, KylverState},
    };

    const EQUINOX_2025_NOON: i64 = 1_742_472_000; // 2025-03-20T12:00:00Z

    #[derive(Default)]
    struct MockDrmState {
        next_blob_id: u64,
        live_blobs: HashSet<u64>,
        set_calls: Vec<(u32, u32, u64)>,
        fail_set_property: bool,
        fail_nonzero_set_property: bool,
    }

    struct MockDrmDevice {
        dummy_fd: File,
        state: RefCell<MockDrmState>,
    }

    impl MockDrmDevice {
        fn new() -> Self {
            Self {
                dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                state: RefCell::new(MockDrmState {
                    next_blob_id: 200,
                    ..MockDrmState::default()
                }),
            }
        }
    }

    impl AsFd for MockDrmDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.dummy_fd.as_fd()
        }
    }

    impl BasicDrmDevice for MockDrmDevice {}

    impl ControlDevice for MockDrmDevice {
        fn set_property<T: ResourceHandle>(
            &self,
            handle: T,
            prop: property::Handle,
            value: property::RawValue,
        ) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.set_calls.push((handle.into(), prop.into(), value));
            if st.fail_set_property || (st.fail_nonzero_set_property && value != 0) {
                return Err(io::Error::other("simulated kernel CTM rejection"));
            }
            Ok(())
        }

        fn create_property_blob<T>(&self, _data: &T) -> io::Result<property::Value<'static>> {
            let mut st = self.state.borrow_mut();
            let id = st.next_blob_id;
            st.next_blob_id += 1;
            st.live_blobs.insert(id);
            Ok(property::Value::Blob(id))
        }

        fn destroy_property_blob(&self, blob: u64) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.live_blobs.remove(&blob);
            Ok(())
        }
    }

    fn test_crtc() -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(51).expect("non-zero crtc"))
    }

    fn test_prop() -> property::Handle {
        property::Handle::from(NonZeroU32::new(88).expect("non-zero prop"))
    }

    #[test]
    fn night_light_toml_atomic_round_trip_persistence_and_corrupt_recovery() {
        let dir = TempDir::new().expect("create tempdir");
        let path = dir.path().join("nested").join("night_light.toml");

        // Missing file loads default disabled config cleanly.
        let mut mgr = NightLightManager::load_from_path(&path);
        assert_eq!(mgr.path(), Some(path.as_path()));
        assert!(!mgr.config().enabled);
        assert_eq!(mgr.config().mode, NightLightMode::Off);
        assert_eq!(mgr.effective_kelvin(), 6500);

        // Apply solar schedule + warm temperature -> persists atomically with no leftover temp file.
        let now = Instant::now();
        let mutated = mgr
            .apply_command_at(
                NightLightCommand::Set {
                    temperature_k: Some(3400),
                    mode: Some("solar".to_owned()),
                    start_minute: None,
                    end_minute: None,
                    latitude_deg: Some(51.5074),
                    longitude_deg: Some(-0.1278),
                    transition_mins: Some(25),
                },
                now,
                EQUINOX_2025_NOON,
                0,
            )
            .expect("apply solar set");
        assert!(mutated);
        assert!(path.is_file(), "night_light.toml must exist after save");

        // Verify no stray temp files remain in the directory.
        let entries: Vec<_> = std::fs::read_dir(dir.path().join("nested"))
            .expect("read config dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["night_light.toml".to_owned()]);

        // Reload into a fresh manager and verify exact round-trip equality.
        let reloaded = NightLightManager::load_from_path(&path);
        assert_eq!(reloaded.config(), mgr.config());
        assert!(reloaded.config().enabled);
        assert_eq!(reloaded.config().night_temp_k, 3400);
        assert_eq!(reloaded.config().transition_mins, 25);
        assert_eq!(
            reloaded.config().mode,
            NightLightMode::AutoSolar {
                latitude_deg: 51.5074,
                longitude_deg: -0.1278,
            }
        );

        // Corrupt TOML recovers gracefully to default without panicking.
        std::fs::write(&path, "not valid = [ toml").expect("write corrupt toml");
        let recovered = NightLightManager::load_from_path(&path);
        assert_eq!(recovered.config(), NightLightConfig::default());
    }

    #[test]
    fn smooth_1200ms_toggle_interpolation_and_mid_ramp_reversal() {
        let t0 = Instant::now();
        let mut mgr = NightLightManager::from_config_at(
            NightLightConfig {
                enabled: false,
                mode: NightLightMode::Manual,
                day_temp_k: 6500,
                night_temp_k: 3500,
                transition_mins: 30,
            },
            None,
            t0,
            EQUINOX_2025_NOON,
            0,
        );
        assert_eq!(mgr.effective_kelvin(), 6500);
        assert!(!mgr.is_toggle_ramping());
        assert_eq!(mgr.next_wakeup(t0), None);

        // Toggle ON -> ramps smoothly from 6500K to 3500K over 1200ms (half-cosine).
        mgr.apply_command_at(NightLightCommand::Toggle, t0, EQUINOX_2025_NOON, 0)
            .expect("toggle on");
        assert!(mgr.config().enabled);
        assert!(mgr.evaluation().active);
        assert!(mgr.is_toggle_ramping());
        assert_eq!(mgr.effective_kelvin(), 6500);
        assert!(mgr.next_wakeup(t0).is_some());

        // At 300ms (t = 0.25): ease-in-out is 0.5 * (1 - cos(pi/4)) ≈ 0.1464 -> ~6061K.
        let t300 = t0 + Duration::from_millis(300);
        assert!(mgr.tick_at(t300, EQUINOX_2025_NOON, 0));
        let k300 = mgr.effective_kelvin();
        assert!(
            (6000..=6120).contains(&k300),
            "expected ~6061K at 300ms, got {k300}K"
        );

        // At 600ms (exact midpoint, t = 0.5): exact midpoint 5000K.
        let t600 = t0 + Duration::from_millis(600);
        assert!(mgr.tick_at(t600, EQUINOX_2025_NOON, 0));
        assert_eq!(mgr.effective_kelvin(), 5000);
        assert!(mgr.is_toggle_ramping());

        // At 900ms (t = 0.75): symmetric ~3939K.
        let t900 = t0 + Duration::from_millis(900);
        assert!(mgr.tick_at(t900, EQUINOX_2025_NOON, 0));
        let k900 = mgr.effective_kelvin();
        assert!(
            (3880..=4000).contains(&k900),
            "expected ~3939K at 900ms, got {k900}K"
        );

        // At 1200ms: settles cleanly at 3500K and stops ramping (zero idle polling in Manual).
        let t1200 = t0 + TOGGLE_RAMP_DURATION;
        assert!(mgr.tick_at(t1200, EQUINOX_2025_NOON, 0));
        assert_eq!(mgr.effective_kelvin(), 3500);
        assert!(!mgr.is_toggle_ramping());
        assert_eq!(mgr.next_wakeup(t1200), None);

        // Toggle OFF -> ramps smoothly from 3500K back to 6500K; interrupt at 600ms (5000K)
        // and reverse back ON -> must smoothly ramp from 5000K -> 3500K without snapping!
        let t_off = t1200 + Duration::from_secs(1);
        mgr.apply_command_at(NightLightCommand::Off, t_off, EQUINOX_2025_NOON, 0)
            .expect("toggle off");
        let t_off_mid = t_off + Duration::from_millis(600);
        assert!(mgr.tick_at(t_off_mid, EQUINOX_2025_NOON, 0));
        assert_eq!(mgr.effective_kelvin(), 5000);

        mgr.apply_command_at(NightLightCommand::On, t_off_mid, EQUINOX_2025_NOON, 0)
            .expect("reverse back on mid-ramp");
        // Immediate kelvin must remain 5000K (no snap back to 6500K).
        assert_eq!(mgr.effective_kelvin(), 5000);
        // Halfway through reversal (600ms later): midpoint between 5000K and 3500K = 4250K.
        assert!(mgr.tick_at(t_off_mid + Duration::from_millis(600), EQUINOX_2025_NOON, 0));
        assert_eq!(mgr.effective_kelvin(), 4250);
        // End of reversal (1200ms later): 3500K.
        assert!(mgr.tick_at(t_off_mid + TOGGLE_RAMP_DURATION, EQUINOX_2025_NOON, 0));
        assert_eq!(mgr.effective_kelvin(), 3500);
        assert!(!mgr.is_toggle_ramping());
    }

    #[test]
    fn adaptive_tick_cadence_uses_1s_in_transition_and_30s_when_idle() {
        let day0 = EQUINOX_2025_NOON - 12 * 3600;
        let cfg = NightLightConfig {
            enabled: true,
            mode: NightLightMode::Schedule {
                start_minute: 21 * 60,
                end_minute: 7 * 60,
            },
            day_temp_k: 6500,
            night_temp_k: 3500,
            transition_mins: 30,
        };
        let t0 = Instant::now();

        // At 12:00 local (plateau) -> 30s idle cadence.
        let mut idle_mgr = NightLightManager::from_config_at(cfg, None, t0, day0 + 12 * 3600, 0);
        assert!(!idle_mgr.is_in_schedule_transition());
        assert_eq!(idle_mgr.tick_cadence(), IDLE_CADENCE);
        assert_eq!(idle_mgr.next_wakeup(t0), Some(IDLE_CADENCE));

        // 10s later: still idle, not re-evaluated yet.
        assert!(!idle_mgr.tick_at(t0 + Duration::from_secs(10), day0 + 12 * 3600 + 10, 0));
        assert_eq!(
            idle_mgr.next_wakeup(t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(20))
        );

        // At 21:00 local (mid-ramp, progress == 0.5) -> 1s active transition cadence!
        let mut ramp_mgr = NightLightManager::from_config_at(cfg, None, t0, day0 + 21 * 3600, 0);
        assert!(ramp_mgr.is_in_schedule_transition());
        assert_eq!(ramp_mgr.tick_cadence(), ACTIVE_TRANSITION_CADENCE);
        assert_eq!(ramp_mgr.next_wakeup(t0), Some(ACTIVE_TRANSITION_CADENCE));
        assert_eq!(ramp_mgr.effective_kelvin(), 5000);

        // Advancing 1s updates kelvin smoothly along the twilight ramp.
        assert!(ramp_mgr.tick_at(t0 + Duration::from_secs(1), day0 + 21 * 3600 + 1, 0));
        assert!(ramp_mgr.effective_kelvin() < 5000);
    }

    #[test]
    fn hardware_ctm_failover_to_shader_on_simulated_set_property_error_and_gamma_yield_resume() {
        let drm = MockDrmDevice::new();
        let crtc = test_crtc();
        let prop = test_prop();
        let out_id = OutputId(1);
        let mut ctrl = DrmCtmController::from_probed_property_for_test(prop, true);
        let mut failure_logged = false;

        // 1. Healthy hardware CTM at 3400K: shader_ctm = None, has_ctm_color_override = false
        //    (Direct Scanout preserved!).
        let applied_hw = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            false,
            3400,
            &mut failure_logged,
        );
        assert!(applied_hw.hardware_ctm_active);
        assert!(!applied_hw.failed_over_to_shader);
        assert_eq!(applied_hw.plan.shader_ctm, None);
        assert!(!applied_hw.plan.has_ctm_color_override);
        assert_eq!(applied_hw.plan.gamma_lut, GammaLutPolicy::Identity);
        assert!(!failure_logged);
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);

        // 2. Simulated driver rejection on set_property when switching to 2700K:
        //    must clean up rejected blob (zero leak!), log once, and seamlessly fall back to
        //    shader_ctm = Some(from_kelvin(2700)) with has_ctm_color_override = true.
        drm.state.borrow_mut().fail_set_property = true;
        let failed_over = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            false,
            2700,
            &mut failure_logged,
        );
        assert!(!failed_over.hardware_ctm_active);
        assert!(failed_over.failed_over_to_shader);
        assert!(failure_logged);
        assert!(failed_over.plan.has_ctm_color_override);
        assert_eq!(
            failed_over.plan.shader_ctm,
            Some(ColorTransformMatrix::from_kelvin(2700))
        );
        assert_eq!(failed_over.plan.ctm_matrix, ColorTransformMatrix::IDENTITY);
        // Only the previously active blob remains live (newly rejected blob was destroyed).
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);

        // 3. Driver recovers: applying 2700K succeeds on hardware again, clearing shader fallback
        //    and restoring Direct Scanout eligibility.
        drm.state.borrow_mut().fail_set_property = false;
        let recovered = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            false,
            2700,
            &mut failure_logged,
        );
        assert!(recovered.hardware_ctm_active);
        assert!(!recovered.failed_over_to_shader);
        assert!(!failure_logged);
        assert_eq!(recovered.plan.shader_ctm, None);
        assert!(!recovered.plan.has_ctm_color_override);

        // 4. External `zwlr_gamma_control_v1` client takes control -> Night Light yields:
        //    hardware CTM cleared to identity (0), shader_ctm = None, gamma_lut = ClientLut.
        let yielded = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            true,
            2700,
            &mut failure_logged,
        );
        assert!(!yielded.hardware_ctm_active);
        assert!(!yielded.failed_over_to_shader);
        assert_eq!(yielded.plan.gamma_lut, GammaLutPolicy::ClientLut);
        assert_eq!(yielded.plan.ctm_matrix, ColorTransformMatrix::IDENTITY);
        assert_eq!(yielded.plan.shader_ctm, None);
        assert!(!yielded.plan.has_ctm_color_override);
        assert!(drm.state.borrow().live_blobs.is_empty());
        assert_eq!(drm.state.borrow().set_calls.last(), Some(&(51, 88, 0)));

        // 5. Gamma client releases ownership -> Night Light resumes on hardware CTM automatically!
        let resumed = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            false,
            2700,
            &mut failure_logged,
        );
        assert!(resumed.hardware_ctm_active);
        assert_eq!(resumed.plan.gamma_lut, GammaLutPolicy::Identity);
        assert_eq!(resumed.plan.shader_ctm, None);
        assert!(!resumed.plan.has_ctm_color_override);
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);
    }

    #[test]
    fn mid_session_ctm_failover_clears_stale_hardware_blob_preventing_double_ctm() {
        let drm = MockDrmDevice::new();
        let crtc = test_crtc();
        let prop = test_prop();
        let out_id = OutputId(1);
        let mut ctrl = DrmCtmController::from_probed_property_for_test(prop, true);
        let mut failure_logged = false;

        // First establish an active hardware CTM blob at 3800K.
        let initial = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            false,
            3800,
            &mut failure_logged,
        );
        assert!(initial.hardware_ctm_active);
        assert!(ctrl.is_active());
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);

        // Now reject any subsequent non-zero CTM blob while still accepting `0` (identity bypass).
        // Failing over to shader CTM at 2700K MUST clear the stale 3800K hardware blob so hardware
        // CTM and shader CTM are never double-applied!
        drm.state.borrow_mut().fail_nonzero_set_property = true;
        let failed_over = apply_output_color_plan(
            &drm,
            crtc,
            &mut ctrl,
            out_id,
            false,
            2700,
            &mut failure_logged,
        );
        assert!(!failed_over.hardware_ctm_active);
        assert!(failed_over.failed_over_to_shader);
        assert!(failed_over.plan.has_ctm_color_override);
        assert_eq!(
            failed_over.plan.shader_ctm,
            Some(ColorTransformMatrix::from_kelvin(2700))
        );
        assert!(!ctrl.is_active());
        assert!(
            drm.state.borrow().live_blobs.is_empty(),
            "stale active hardware CTM blob must be cleared and destroyed on shader failover"
        );
        assert_eq!(drm.state.borrow().set_calls.last(), Some(&(51, 88, 0)));
    }

    #[test]
    fn ipc_night_light_dispatch_round_trips_get_on_off_toggle_and_set() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-night-light-ipc-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.night_light = NightLightManager::in_memory();

        let dir = TempDir::new().expect("tempdir");
        let sock = dir.path().join("night-light-ipc.sock");
        let mut ipc = IpcServer::bind(sock.clone()).expect("bind ipc");

        let call = |ipc: &mut IpcServer,
                    state: &mut KylverState,
                    req: ControlRequest|
         -> ControlResponse {
            let sock_clone = sock.clone();
            let handle = std::thread::spawn(move || send_request(&sock_clone, &req));
            let deadline = Instant::now() + Duration::from_secs(2);
            while !handle.is_finished() && Instant::now() < deadline {
                let _ = ipc.poll(state);
                std::thread::sleep(Duration::from_millis(2));
            }
            handle
                .join()
                .expect("client thread joined")
                .expect("ipc round trip succeeded")
        };

        // Initial Get reports disabled default.
        let resp = call(
            &mut ipc,
            &mut state,
            ControlRequest::NightLight {
                command: NightLightCommand::Get,
            },
        );
        let ControlResponse::Ok { data: Some(d), .. } = resp else {
            panic!("expected Ok with NightLightSnapshot data, got {resp:?}");
        };
        let snap: NightLightSnapshot = serde_json::from_value(d).expect("decode snapshot");
        assert!(!snap.enabled);
        assert!(!snap.active);
        assert_eq!(snap.mode, "off");
        assert_eq!(snap.effective_kelvin, 6500);

        // On -> enables in manual mode.
        let resp = call(
            &mut ipc,
            &mut state,
            ControlRequest::NightLight {
                command: NightLightCommand::On,
            },
        );
        let ControlResponse::Ok { data: Some(d), .. } = resp else {
            panic!("expected Ok for On, got {resp:?}");
        };
        let snap: NightLightSnapshot = serde_json::from_value(d).expect("decode On snapshot");
        assert!(snap.enabled);
        assert!(snap.active);
        assert_eq!(snap.mode, "manual");
        assert_eq!(snap.target_night_kelvin, 4000);

        // Set warm temperature 3200K + schedule.
        let resp = call(
            &mut ipc,
            &mut state,
            ControlRequest::NightLight {
                command: NightLightCommand::Set {
                    temperature_k: Some(3200),
                    mode: Some("schedule".to_owned()),
                    start_minute: Some(21 * 60),
                    end_minute: Some(7 * 60),
                    latitude_deg: None,
                    longitude_deg: None,
                    transition_mins: Some(20),
                },
            },
        );
        let ControlResponse::Ok { data: Some(d), .. } = resp else {
            panic!("expected Ok for Set, got {resp:?}");
        };
        let snap: NightLightSnapshot = serde_json::from_value(d).expect("decode Set snapshot");
        assert!(snap.enabled);
        assert_eq!(snap.mode, "schedule");
        assert_eq!(snap.target_night_kelvin, 3200);

        // Invalid temperature -> clean Err.
        let err_resp = call(
            &mut ipc,
            &mut state,
            ControlRequest::NightLight {
                command: NightLightCommand::Set {
                    temperature_k: Some(900),
                    mode: None,
                    start_minute: None,
                    end_minute: None,
                    latitude_deg: None,
                    longitude_deg: None,
                    transition_mins: None,
                },
            },
        );
        assert!(!err_resp.is_ok());

        // Toggle -> disables while preserving schedule mode.
        let resp = call(
            &mut ipc,
            &mut state,
            ControlRequest::NightLight {
                command: NightLightCommand::Toggle,
            },
        );
        let ControlResponse::Ok { data: Some(d), .. } = resp else {
            panic!("expected Ok for Toggle, got {resp:?}");
        };
        let snap: NightLightSnapshot = serde_json::from_value(d).expect("decode Toggle snapshot");
        assert!(!snap.enabled);
        assert!(!snap.active);
        assert_eq!(snap.mode, "schedule");

        // CompositorSnapshot includes populated `night_light: Some(...)`.
        let comp_snap = state.compositor_snapshot();
        assert_eq!(comp_snap.night_light, Some(snap));
    }

    #[test]
    fn shell_protocol_v3_set_night_light_updates_state_and_broadcasts_snapshot() {
        #[derive(Default)]
        struct ShellV3Client {
            advertised_version: u32,
            manager: Option<KylverShellManagerV1>,
            snapshots: Vec<CompositorSnapshot>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for ShellV3Client {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.advertised_version = version;
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
            }
        }

        impl Dispatch<KylverShellManagerV1, ()> for ShellV3Client {
            fn event(
                state: &mut Self,
                _: &KylverShellManagerV1,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ClientManagerEvent::StateSnapshot { json_payload } = event
                    && let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload)
                {
                    state.snapshots.push(snap);
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-v3-night-light-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.night_light = NightLightManager::in_memory();

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");

        let conn = Connection::from_socket(client_sock).expect("connect shell client");
        let mut queue = conn.new_event_queue::<ShellV3Client>();
        let qh = queue.handle();
        let mut client = ShellV3Client::default();
        let _registry = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<ShellV3Client>,
                    client: &mut ShellV3Client| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.advertised_version >= 3,
            "kylver_shell_manager_v1 must advertise >= v3 for set_night_light, got {}",
            client.advertised_version
        );
        let mgr = client
            .manager
            .clone()
            .expect("bound kylver_shell_manager_v1");

        // Send v3 set_night_light(enabled=1, temp=3400, mode="manual") from kylver-shell.
        mgr.set_night_light(1, 3400, "manual".to_owned());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(state.night_light.config().enabled);
        assert_eq!(state.night_light.config().night_temp_k, 3400);
        assert_eq!(state.night_light.config().mode, NightLightMode::Manual);

        let latest = client
            .snapshots
            .last()
            .expect("received updated CompositorSnapshot")
            .night_light
            .as_ref()
            .expect("night_light snapshot present");
        assert!(latest.enabled);
        assert!(latest.active);
        assert_eq!(latest.target_night_kelvin, 3400);
        assert_eq!(latest.mode, "manual");
    }
}
