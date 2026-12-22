// SPDX-License-Identifier: MIT

//! Persistent `~/.config/kylver/hdr.toml` configuration store with atomic hidden-temp writes,
//! byte-exact self-write guarding, 250 ms debounced output edits, live external reload with
//! `session_gen` preservation, Tier 3 in-memory session overrides, and shadow-safe save/reset.

mod calibration;
mod calibration_files;
mod save;

#[cfg(test)]
mod calibration_tests;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime},
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use kylver_core::{
    WindowId,
    hdr::{
        EffectiveOutputCalibration, OutputEdidCalibration, SessionHdrOverride,
        effective_output_calibration,
    },
};
use kylver_protocol::ipc::HdrSaveScope;
use kylver_tokens::hdr::{
    CaptureHdrConfig, CaptureHdrPatch, HdrConfigFile, HdrContentPatch, HdrDefaultsConfig,
    OutputHdrConfig, OutputHdrPatch, SdrToHdrPatch, WindowHdrRule, sanitize_config_file,
    validate_capture_patch, validate_hdr_patch, validate_output_patch, validate_sdr_patch,
    validate_window_rule,
};
use tracing::warn;

pub use calibration::{
    CalibrationLutStatus, CalibrationPatchStatus, CalibrationReloadResult, CalibrationRuntimeState,
    CalibrationStatusQuery, LutReloadRequest, MAX_PATCH_TTL_SECS, MAX_PATCH_WINDOW_AREA_FRACTION,
    MIN_PATCH_TTL_SECS, MIN_PATCH_WINDOW_AREA_FRACTION, OutputCalibrationLutState,
    OutputCalibrationPatchState, OutputCalibrationStatus, PatchSetRequest,
};
pub use calibration_files::{
    CalibrationProfileMetadata, LoadedCubeProfile, PROFILES_DIR_REL, companion_meta_path,
    default_profiles_dir, load_validated_cube_file, profiles_dir_for_config_path,
    resolve_profile_path, write_profile_meta_atomic,
};
pub use save::{
    EffectiveWindowHdrResult, HdrLineageNode, HdrResetOutcome, HdrSaveOutcome,
    MAX_HDR_LINEAGE_DEPTH,
};

/// Default relative path under `$XDG_CONFIG_HOME` / `~/.config`.
const HDR_CONFIG_REL: &str = "kylver/hdr.toml";

/// Debounce interval for high-frequency `set_output_hdr` slider drags.
pub const HDR_OUTPUT_WRITE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Monotonic counter keeping atomic temporary filenames unique within this process.
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Lightweight filesystem fingerprint for fast self-write detection without hashing crates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

impl FileFingerprint {
    fn from_path(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }
}

/// Outcome returned when polling or forcing a reload of `hdr.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrReloadOutcome {
    /// On-disk file matches the compositor's own last write; pending debounced writes were kept.
    IgnoredSelfWrite,
    /// No external change was detected (e.g. file absent and never existed).
    Unchanged,
    /// External change was loaded and sanitized; any stale pending debounced write was discarded.
    Reloaded,
    /// External file existed but failed to parse; previous in-memory config was preserved.
    ReloadFailed,
}

/// Manages `~/.config/kylver/hdr.toml` plus live Tier 3 per-window session state.
#[derive(Debug)]
pub struct HdrConfigStore {
    path: Option<PathBuf>,
    config: HdrConfigFile,
    last_written_fingerprint: Option<FileFingerprint>,
    last_written_bytes: Option<Vec<u8>>,
    pending_write_deadline: Option<Instant>,
    hdr_mutation_gen: u64,
    session_overrides: HashMap<WindowId, SessionHdrOverride>,
    ab_compare_bypass: HashSet<WindowId>,
    calibration: CalibrationRuntimeState,
}

impl Default for HdrConfigStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl HdrConfigStore {
    /// Resolves the canonical user config path (`$XDG_CONFIG_HOME/kylver/hdr.toml` or
    /// `~/.config/kylver/hdr.toml`).
    #[must_use]
    pub fn default_config_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join(HDR_CONFIG_REL));
        }
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config").join(HDR_CONFIG_REL))
    }

    /// Creates an in-memory-only store (zero disk I/O; used in headless/isolated tests).
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            config: HdrConfigFile::default(),
            last_written_fingerprint: None,
            last_written_bytes: None,
            pending_write_deadline: None,
            hdr_mutation_gen: 0,
            session_overrides: HashMap::new(),
            ab_compare_bypass: HashSet::new(),
            calibration: CalibrationRuntimeState::default(),
        }
    }

    /// Loads persisted HDR configuration from [`Self::default_config_path`], tolerating a
    /// missing file cleanly.
    #[must_use]
    pub fn load_default() -> Self {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(path),
            None => Self::in_memory(),
        }
    }

    /// Loads persisted HDR configuration from an explicit path.
    #[must_use]
    pub fn load_from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (config, fp, bytes) = load_sanitized_from_path(&path, &[], None);
        Self {
            path: Some(path),
            config,
            last_written_fingerprint: fp,
            last_written_bytes: bytes,
            pending_write_deadline: None,
            hdr_mutation_gen: 0,
            session_overrides: HashMap::new(),
            ab_compare_bypass: HashSet::new(),
            calibration: CalibrationRuntimeState::default(),
        }
    }

    /// Returns the backing file path, if configured.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn profiles_dir(&self) -> Option<PathBuf> {
        profiles_dir_for_config_path(self.path.as_deref())
    }

    #[must_use]
    pub const fn calibration(&self) -> &CalibrationRuntimeState {
        &self.calibration
    }

    pub const fn calibration_mut(&mut self) -> &mut CalibrationRuntimeState {
        &mut self.calibration
    }

    pub fn reload_output_calibration_lut(
        &mut self,
        output_id: kylver_core::OutputId,
        output: (&str, Option<&str>),
        hdr_enabled: bool,
    ) -> CalibrationReloadResult {
        let (name, serial) = output;
        let dir = self.profiles_dir();
        let cfg = self.output_config_for(name, serial).cloned();
        self.calibration.reload_output_lut(LutReloadRequest {
            output_id,
            hdr_enabled,
            config: cfg.as_ref(),
            profiles_dir: dir.as_deref(),
        })
    }

    pub fn force_clear_calibration_patch(&mut self, output_id: kylver_core::OutputId) -> bool {
        self.calibration.force_clear_patch(output_id)
    }

    pub fn force_clear_all_calibration_patches(&mut self) -> Vec<kylver_core::OutputId> {
        self.calibration.force_clear_all_patches()
    }

    pub fn prune_expired_calibration_patches(
        &mut self,
        now: Instant,
    ) -> Vec<kylver_core::OutputId> {
        self.calibration.prune_expired_patches(now)
    }

    pub fn remove_calibration_output(&mut self, output_id: kylver_core::OutputId) -> bool {
        self.calibration.remove_output(output_id)
    }

    /// Returns the complete in-memory [`HdrConfigFile`].
    #[must_use]
    pub const fn config(&self) -> &HdrConfigFile {
        &self.config
    }

    /// Returns global `[defaults]`.
    #[must_use]
    pub const fn defaults(&self) -> &HdrDefaultsConfig {
        &self.config.defaults
    }

    /// Returns `[capture]` settings.
    #[must_use]
    pub const fn capture(&self) -> &CaptureHdrConfig {
        &self.config.capture
    }

    /// Returns persisted `[[outputs]]` entries in serial-first order.
    #[must_use]
    pub fn outputs(&self) -> &[OutputHdrConfig] {
        &self.config.outputs
    }

    /// Returns ordered `[[window_rules]]` entries.
    #[must_use]
    pub fn window_rules(&self) -> &[WindowHdrRule] {
        &self.config.window_rules
    }

    /// Returns the current monotonic in-memory mutation generation counter.
    #[must_use]
    pub const fn mutation_gen(&self) -> u64 {
        self.hdr_mutation_gen
    }

    /// Advances and returns the next monotonic in-memory mutation generation.
    pub const fn next_mutation_gen(&mut self) -> u64 {
        self.hdr_mutation_gen = self.hdr_mutation_gen.saturating_add(1);
        self.hdr_mutation_gen
    }

    /// Returns `true` when a debounced `hdr.toml` write is queued.
    #[must_use]
    pub const fn has_pending_write(&self) -> bool {
        self.pending_write_deadline.is_some()
    }

    /// Serial-first read lookup into `[[outputs]]`.
    ///
    /// When `serial` is non-empty, matches trimmed `cfg.serial == serial` first, falling back to
    /// an entry matching `name` with no serial (never returning an entry with a conflicting
    /// non-empty serial). When `serial` is empty/absent, matches by trimmed `name`.
    #[must_use]
    pub fn output_config_for(&self, name: &str, serial: Option<&str>) -> Option<&OutputHdrConfig> {
        find_output_index_for_read(&self.config.outputs, name, serial)
            .map(|idx| &self.config.outputs[idx])
    }

    /// Computes post-invariant [`EffectiveOutputCalibration`] for an output.
    #[must_use]
    pub fn effective_calibration(
        &self,
        name: &str,
        serial: Option<&str>,
        edid: OutputEdidCalibration,
    ) -> EffectiveOutputCalibration {
        effective_output_calibration(
            &self.config.defaults,
            self.output_config_for(name, serial),
            edid,
        )
    }

    /// Returns the live Tier 3 [`SessionHdrOverride`] for `win_id`, if any.
    #[must_use]
    pub fn session_override(&self, win_id: WindowId) -> Option<&SessionHdrOverride> {
        self.session_overrides.get(&win_id)
    }

    /// Returns whether live A/B comparison bypass is directly toggled for `win_id`.
    #[must_use]
    pub fn is_ab_compare_bypassed(&self, win_id: WindowId) -> bool {
        self.ab_compare_bypass.contains(&win_id)
    }

    /// Computes effective A/B comparison bypass combining an inherited base state with `win_id`.
    #[must_use]
    pub fn effective_ab_bypass(&self, win_id: WindowId, base_bypass: bool) -> bool {
        base_bypass || self.ab_compare_bypass.contains(&win_id)
    }

    /// Toggles live A/B comparison bypass on `win_id`. Returns `true` if state changed.
    pub fn set_hdr_ab_compare(&mut self, win_id: WindowId, bypass: bool) -> bool {
        if bypass {
            self.ab_compare_bypass.insert(win_id)
        } else {
            self.ab_compare_bypass.remove(&win_id)
        }
    }

    /// Clears all active A/B comparison bypasses and returns the affected window IDs.
    pub fn clear_all_ab_compare(&mut self) -> Vec<WindowId> {
        self.ab_compare_bypass.drain().collect()
    }

    /// Removes all Tier 3 in-memory session state associated with a closed window.
    pub fn remove_window_state(&mut self, win_id: WindowId) -> bool {
        let removed_override = self.session_overrides.remove(&win_id).is_some();
        let removed_ab = self.ab_compare_bypass.remove(&win_id);
        removed_override || removed_ab
    }

    /// Applies a sparse live Tier 3 session override patch to `win_id` (zero disk I/O),
    /// preserving `clear_fields` tombstones and stamping a fresh monotonic `session_gen`.
    ///
    /// # Errors
    /// Returns a validation error if any numeric field in `sdr` or `hdr` is non-finite or out of
    /// range.
    pub fn set_window_session_override(
        &mut self,
        win_id: WindowId,
        sdr: Option<&SdrToHdrPatch>,
        hdr: Option<&HdrContentPatch>,
    ) -> Result<(), String> {
        if let Some(patch) = sdr {
            validate_sdr_patch(patch)?;
        }
        if let Some(patch) = hdr {
            validate_hdr_patch(patch)?;
        }
        if sdr.is_none_or(SdrToHdrPatch::is_empty) && hdr.is_none_or(HdrContentPatch::is_empty) {
            return Ok(());
        }
        let mutation_gen = self.next_mutation_gen();
        let entry = self.session_overrides.entry(win_id).or_default();
        if let Some(patch) = sdr {
            entry.sdr.merge_preserving_clears(patch);
        }
        if let Some(patch) = hdr {
            entry.hdr.merge_preserving_clears(patch);
        }
        entry.session_gen = mutation_gen;
        Ok(())
    }

    /// Clears any live Tier 3 session override for `win_id`.
    pub fn clear_window_session_override(&mut self, win_id: WindowId) -> bool {
        self.session_overrides.remove(&win_id).is_some()
    }

    /// Updates global `[defaults.sdr]` and/or `[defaults.hdr]` strictly and saves atomically.
    ///
    /// # Errors
    /// Returns an error if validation fails or writing `hdr.toml` fails.
    pub fn update_defaults(
        &mut self,
        sdr: Option<&SdrToHdrPatch>,
        hdr: Option<&HdrContentPatch>,
    ) -> Result<HdrDefaultsConfig, String> {
        if let Some(patch) = sdr {
            validate_sdr_patch(patch)?;
        }
        if let Some(patch) = hdr {
            validate_hdr_patch(patch)?;
        }
        let mut next = self.config.clone();
        let base_sdr = kylver_tokens::hdr::SdrToHdrConfig::default();
        let base_hdr = kylver_tokens::hdr::HdrContentConfig::default();
        if let Some(patch) = sdr {
            patch.apply_to(&mut next.defaults.sdr, &base_sdr);
        }
        if let Some(patch) = hdr {
            patch.apply_to(&mut next.defaults.hdr, &base_hdr);
        }
        next.defaults.sdr.itm_peak_nits = next
            .defaults
            .sdr
            .itm_peak_nits
            .max(next.defaults.sdr.sdr_white_nits);
        self.commit_config_now(next)?;
        Ok(self.config.defaults.clone())
    }

    /// Updates `[capture]` strictly and saves atomically.
    ///
    /// # Errors
    /// Returns an error if validation fails or writing `hdr.toml` fails.
    pub fn update_capture(&mut self, patch: &CaptureHdrPatch) -> Result<CaptureHdrConfig, String> {
        validate_capture_patch(patch)?;
        let mut next = self.config.clone();
        patch.apply_to(&mut next.capture);
        self.commit_config_now(next)?;
        Ok(self.config.capture)
    }

    /// Applies a sparse [`OutputHdrPatch`] using serial-first upsert (refreshing `name` on serial
    /// match and never clobbering a conflicting non-empty serial).
    ///
    /// When `debounced` is `true`, updates memory immediately and schedules an atomic disk write
    /// after [`HDR_OUTPUT_WRITE_DEBOUNCE`]; otherwise writes atomically right away.
    ///
    /// # Errors
    /// Returns an error if validation fails, `name` is blank, or an immediate disk write fails.
    pub fn upsert_output_patch(
        &mut self,
        name: &str,
        serial: Option<&str>,
        patch: &OutputHdrPatch,
        debounced: bool,
    ) -> Result<OutputHdrConfig, String> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err("output name must not be empty".to_owned());
        }
        validate_output_patch(patch)?;
        let trimmed_serial = serial
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let mut next = self.config.clone();
        let entry_idx =
            find_output_index_for_upsert(&next.outputs, trimmed_name, trimmed_serial.as_deref());
        let updated = if let Some(idx) = entry_idx {
            let entry = &mut next.outputs[idx];
            entry.name = trimmed_name.to_owned();
            if entry.serial.trim().is_empty()
                && let Some(ref s) = trimmed_serial
            {
                entry.serial.clone_from(s);
            }
            patch.apply_to(entry);
            entry.clone()
        } else {
            let mut entry = OutputHdrConfig {
                name: trimmed_name.to_owned(),
                serial: trimmed_serial.unwrap_or_default(),
                ..OutputHdrConfig::default()
            };
            patch.apply_to(&mut entry);
            next.outputs.push(entry.clone());
            entry
        };

        if debounced {
            self.config = next;
            if self.path.is_some() {
                self.pending_write_deadline = Some(Instant::now() + HDR_OUTPUT_WRITE_DEBOUNCE);
            }
        } else {
            self.commit_config_now(next)?;
        }
        Ok(updated)
    }

    /// Inserts a new rule at the end of `[[window_rules]]` or updates an existing rule with the
    /// same `id` in place (preserving precedence order), strips any `clear_fields`, stamps
    /// `session_gen`, and writes atomically.
    ///
    /// # Errors
    /// Returns an error if validation fails or writing `hdr.toml` fails.
    pub fn upsert_rule(&mut self, mut rule: WindowHdrRule) -> Result<WindowHdrRule, String> {
        rule.id = rule.id.trim().to_owned();
        if rule.id.is_empty() {
            return Err("window rule id must not be empty".to_owned());
        }
        rule.label = truncate_utf8(&rule.label, 256).to_owned();
        rule.sdr.clear_fields.clear();
        rule.hdr.clear_fields.clear();
        validate_window_rule(&rule)?;

        let mut next = self.config.clone();
        let mutation_gen = self.hdr_mutation_gen.saturating_add(1);
        rule.session_gen = mutation_gen;
        if let Some(existing) = next.window_rules.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule.clone();
        } else {
            next.window_rules.push(rule.clone());
        }
        self.commit_config_now(next)?;
        self.hdr_mutation_gen = mutation_gen;
        Ok(rule)
    }

    /// Deletes a persisted `[[window_rules]]` entry by `id` and writes atomically if removed.
    ///
    /// # Errors
    /// Returns an error if writing `hdr.toml` fails.
    pub fn delete_rule(&mut self, id: &str) -> Result<bool, String> {
        let trimmed = id.trim();
        let mut next = self.config.clone();
        let before = next.window_rules.len();
        next.window_rules.retain(|r| r.id != trimmed);
        if next.window_rules.len() == before {
            return Ok(false);
        }
        self.commit_config_now(next)?;
        Ok(true)
    }

    /// Checks whether `hdr.toml` changed on disk outside this process, ignoring delayed self-write
    /// events without cancelling pending debounced output writes.
    pub fn reload_if_external_change(&mut self) -> HdrReloadOutcome {
        let Some(ref path) = self.path else {
            return HdrReloadOutcome::Unchanged;
        };
        let Some(fp) = FileFingerprint::from_path(path) else {
            if self.last_written_bytes.is_some() {
                self.config = HdrConfigFile::default();
                self.last_written_fingerprint = None;
                self.last_written_bytes = None;
                self.pending_write_deadline = None;
                return HdrReloadOutcome::Reloaded;
            }
            return HdrReloadOutcome::Unchanged;
        };
        if self.last_written_fingerprint.as_ref() == Some(&fp) {
            return HdrReloadOutcome::IgnoredSelfWrite;
        }
        let Ok(raw_bytes) = fs::read(path) else {
            return HdrReloadOutcome::ReloadFailed;
        };
        if self.last_written_bytes.as_deref() == Some(raw_bytes.as_slice()) {
            self.last_written_fingerprint = Some(fp);
            return HdrReloadOutcome::IgnoredSelfWrite;
        }
        self.apply_external_bytes(raw_bytes, fp)
    }

    /// Unconditionally reloads `hdr.toml` from disk (discarding any pending debounced write).
    ///
    /// # Errors
    /// Returns an error if the backing file exists and fails UTF-8 or TOML parsing.
    pub fn reload_force(&mut self) -> Result<HdrReloadOutcome, String> {
        let Some(ref path) = self.path else {
            return Ok(HdrReloadOutcome::Unchanged);
        };
        let Some(fp) = FileFingerprint::from_path(path) else {
            self.config = HdrConfigFile::default();
            self.last_written_fingerprint = None;
            self.last_written_bytes = None;
            self.pending_write_deadline = None;
            return Ok(HdrReloadOutcome::Reloaded);
        };
        let raw_bytes =
            fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        let raw_str = std::str::from_utf8(&raw_bytes)
            .map_err(|err| format!("hdr.toml is not valid UTF-8: {err}"))?;
        let mut parsed = toml::from_str::<HdrConfigFile>(raw_str)
            .map_err(|err| format!("failed to parse hdr.toml: {err}"))?;
        let next_gen = self.sanitize_and_stamp_reloaded(&mut parsed, path);
        self.config = parsed;
        self.hdr_mutation_gen = next_gen;
        self.last_written_fingerprint = Some(fp);
        self.last_written_bytes = Some(raw_bytes);
        self.pending_write_deadline = None;
        Ok(HdrReloadOutcome::Reloaded)
    }

    /// Writes any pending debounced output patch once its deadline has elapsed.
    pub fn poll_debounced_write(&mut self, now: Instant) -> bool {
        let Some(deadline) = self.pending_write_deadline else {
            return false;
        };
        if now < deadline {
            return false;
        }
        match self.flush_pending_write() {
            Ok(flushed) => flushed,
            Err(err) => {
                warn!(error = %err, "failed to flush debounced hdr.toml write");
                false
            }
        }
    }

    /// Synchronously flushes any pending debounced write (invoked on shutdown / `SIGTERM`).
    ///
    /// # Errors
    /// Returns an error if serializing or atomically replacing `hdr.toml` fails.
    pub fn flush_pending_write(&mut self) -> anyhow::Result<bool> {
        if self.pending_write_deadline.is_none() {
            return Ok(false);
        }
        let Some(ref path) = self.path else {
            self.pending_write_deadline = None;
            return Ok(false);
        };
        let bytes = toml::to_string_pretty(&self.config)?.into_bytes();
        let fp = write_atomic(path, &bytes)?;
        self.pending_write_deadline = None;
        self.last_written_fingerprint = fp;
        self.last_written_bytes = Some(bytes);
        Ok(true)
    }

    /// Resolves effective window HDR settings across a transient ancestor lineage slice.
    #[must_use]
    pub fn resolve_effective_window_hdr(
        &self,
        lineage: &[HdrLineageNode<'_>],
        output_cfg: Option<&OutputHdrConfig>,
        calibration: EffectiveOutputCalibration,
    ) -> Option<EffectiveWindowHdrResult> {
        save::resolve_effective_window_hdr(self, lineage, output_cfg, calibration)
    }

    /// Computes unified target-dominance availability flags for the four save scopes.
    #[must_use]
    pub fn save_scope_availability(
        &self,
        lineage: &[HdrLineageNode<'_>],
        output_cfg: Option<&OutputHdrConfig>,
        calibration: EffectiveOutputCalibration,
    ) -> kylver_tokens::hdr::SaveScopeAvailability {
        save::save_scope_availability(self, lineage, output_cfg, calibration)
    }

    /// Shadow-safe persistence of a window's effective HDR overrides into `hdr.toml`.
    ///
    /// # Errors
    /// Returns an error if the target scope is invalid/shadowed, lineage is empty, or disk write
    /// fails.
    pub fn save_window_hdr(
        &mut self,
        lineage: &[HdrLineageNode<'_>],
        output_cfg: Option<&OutputHdrConfig>,
        calibration: EffectiveOutputCalibration,
        scope: HdrSaveScope,
        label: &str,
        output_scoped: bool,
    ) -> Result<HdrSaveOutcome, String> {
        save::save_window_hdr(
            self,
            lineage,
            output_cfg,
            calibration,
            scope,
            label,
            output_scoped,
        )
    }

    /// Clears `win_id`'s live session override and, when `delete_saved` is `true` and the window
    /// is not inheriting from an ancestor, deletes its own active persisted rule by `id`.
    ///
    /// # Errors
    /// Returns an error if deleting the persisted rule fails to write `hdr.toml`.
    pub fn reset_window_hdr(
        &mut self,
        lineage: &[HdrLineageNode<'_>],
        output_cfg: Option<&OutputHdrConfig>,
        calibration: EffectiveOutputCalibration,
        delete_saved: bool,
    ) -> Result<HdrResetOutcome, String> {
        save::reset_window_hdr(self, lineage, output_cfg, calibration, delete_saved)
    }

    fn commit_config_now(&mut self, next: HdrConfigFile) -> Result<(), String> {
        if let Some(ref path) = self.path {
            let bytes = toml::to_string_pretty(&next)
                .map_err(|err| format!("failed to serialize hdr.toml: {err}"))?
                .into_bytes();
            let fp = write_atomic(path, &bytes)
                .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
            self.last_written_fingerprint = fp;
            self.last_written_bytes = Some(bytes);
        }
        self.pending_write_deadline = None;
        self.config = next;
        Ok(())
    }

    fn apply_external_bytes(
        &mut self,
        raw_bytes: Vec<u8>,
        fp: FileFingerprint,
    ) -> HdrReloadOutcome {
        let Some(ref path) = self.path.clone() else {
            return HdrReloadOutcome::Unchanged;
        };
        let Ok(raw_str) = std::str::from_utf8(&raw_bytes) else {
            warn!(path = %path.display(), "hdr.toml contains invalid UTF-8; preserving previous config");
            return HdrReloadOutcome::ReloadFailed;
        };
        let mut parsed = match toml::from_str::<HdrConfigFile>(raw_str) {
            Ok(parsed) => parsed,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to parse hdr.toml; preserving previous config");
                return HdrReloadOutcome::ReloadFailed;
            }
        };
        let next_gen = self.sanitize_and_stamp_reloaded(&mut parsed, path);
        self.config = parsed;
        self.hdr_mutation_gen = next_gen;
        self.last_written_fingerprint = Some(fp);
        self.last_written_bytes = Some(raw_bytes);
        self.pending_write_deadline = None;
        HdrReloadOutcome::Reloaded
    }

    fn sanitize_and_stamp_reloaded(&self, parsed: &mut HdrConfigFile, path: &Path) -> u64 {
        let mut next_gen = self.hdr_mutation_gen;
        sanitize_loaded_config(parsed, path, &self.config.window_rules, Some(&mut next_gen));
        next_gen
    }
}

fn load_sanitized_from_path(
    path: &Path,
    prev_rules: &[WindowHdrRule],
    next_gen: Option<&mut u64>,
) -> (HdrConfigFile, Option<FileFingerprint>, Option<Vec<u8>>) {
    let Some(fp) = FileFingerprint::from_path(path) else {
        return (HdrConfigFile::default(), None, None);
    };
    let Ok(raw_bytes) = fs::read(path) else {
        return (HdrConfigFile::default(), None, None);
    };
    let Ok(raw_str) = std::str::from_utf8(&raw_bytes) else {
        warn!(path = %path.display(), "hdr.toml contains invalid UTF-8; using defaults");
        return (HdrConfigFile::default(), Some(fp), Some(raw_bytes));
    };
    let mut parsed = match toml::from_str::<HdrConfigFile>(raw_str) {
        Ok(parsed) => parsed,
        Err(err) => {
            warn!(path = %path.display(), error = %err, "failed to parse hdr.toml; using defaults");
            return (HdrConfigFile::default(), Some(fp), Some(raw_bytes));
        }
    };
    sanitize_loaded_config(&mut parsed, path, prev_rules, next_gen);
    (parsed, Some(fp), Some(raw_bytes))
}

fn sanitize_loaded_config(
    config: &mut HdrConfigFile,
    path: &Path,
    prev_rules: &[WindowHdrRule],
    mut next_gen: Option<&mut u64>,
) {
    let warnings = sanitize_config_file(config);
    for warning in warnings {
        warn!(path = %path.display(), %warning, "sanitized invalid hdr.toml value");
    }

    // Never persist or honor tombstones inside `hdr.toml` output defaults or saved rules.
    for out in &mut config.outputs {
        if !out.sdr_defaults.clear_fields.is_empty() || !out.hdr_defaults.clear_fields.is_empty() {
            warn!(
                path = %path.display(),
                output = %out.name,
                "stripping clear_fields tombstones from persisted output defaults in hdr.toml"
            );
            out.sdr_defaults.clear_fields.clear();
            out.hdr_defaults.clear_fields.clear();
        }
    }

    dedup_and_stamp_rules(&mut config.window_rules, path, prev_rules, &mut next_gen);
}

fn dedup_and_stamp_rules(
    rules: &mut Vec<WindowHdrRule>,
    path: &Path,
    prev_rules: &[WindowHdrRule],
    next_gen: &mut Option<&mut u64>,
) {
    let mut deduped: Vec<WindowHdrRule> = Vec::with_capacity(rules.len());
    for mut rule in std::mem::take(rules) {
        let trimmed_id = rule.id.trim().to_owned();
        if trimmed_id.is_empty() {
            warn!(path = %path.display(), "dropping window rule with empty id from hdr.toml");
            continue;
        }
        rule.id = trimmed_id;
        if !rule.sdr.clear_fields.is_empty() || !rule.hdr.clear_fields.is_empty() {
            warn!(
                path = %path.display(),
                rule_id = %rule.id,
                "stripping clear_fields tombstones from persisted window rule in hdr.toml"
            );
            rule.sdr.clear_fields.clear();
            rule.hdr.clear_fields.clear();
        }
        if let Some(pos) = deduped.iter().position(|existing| existing.id == rule.id) {
            warn!(
                path = %path.display(),
                rule_id = %rule.id,
                "duplicate window rule id in hdr.toml; keeping later entry"
            );
            deduped.remove(pos);
        }
        rule.session_gen = match find_unchanged_rule_gen(prev_rules, &rule) {
            Some(prev_gen) => prev_gen,
            None => match next_gen.as_deref_mut() {
                Some(gen_counter) => {
                    *gen_counter = gen_counter.saturating_add(1);
                    *gen_counter
                }
                None => 0,
            },
        };
        deduped.push(rule);
    }
    *rules = deduped;
}

fn find_unchanged_rule_gen(prev_rules: &[WindowHdrRule], rule: &WindowHdrRule) -> Option<u64> {
    prev_rules
        .iter()
        .find(|prev| {
            prev.id == rule.id
                && prev.enabled == rule.enabled
                && prev.matcher == rule.matcher
                && prev.sdr == rule.sdr
                && prev.hdr == rule.hdr
        })
        .map(|prev| prev.session_gen)
}

fn find_output_index_for_read(
    outputs: &[OutputHdrConfig],
    name: &str,
    serial: Option<&str>,
) -> Option<usize> {
    let trimmed_name = name.trim();
    let trimmed_serial = serial.map(str::trim).filter(|s| !s.is_empty());
    if let Some(req_serial) = trimmed_serial {
        if let Some(idx) = outputs
            .iter()
            .position(|cfg| cfg.serial.trim() == req_serial)
        {
            return Some(idx);
        }
        return outputs
            .iter()
            .position(|cfg| cfg.name.trim() == trimmed_name && cfg.serial.trim().is_empty());
    }
    outputs
        .iter()
        .position(|cfg| cfg.name.trim() == trimmed_name)
}

fn find_output_index_for_upsert(
    outputs: &[OutputHdrConfig],
    name: &str,
    serial: Option<&str>,
) -> Option<usize> {
    let trimmed_name = name.trim();
    let trimmed_serial = serial.map(str::trim).filter(|s| !s.is_empty());
    if let Some(req_serial) = trimmed_serial {
        if let Some(idx) = outputs
            .iter()
            .position(|cfg| cfg.serial.trim() == req_serial)
        {
            return Some(idx);
        }
        return outputs
            .iter()
            .position(|cfg| cfg.name.trim() == trimmed_name && cfg.serial.trim().is_empty());
    }
    outputs
        .iter()
        .position(|cfg| cfg.name.trim() == trimmed_name && cfg.serial.trim().is_empty())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<Option<FileFingerprint>> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        fs::create_dir_all(dir)?;
    }
    let dir = parent.unwrap_or_else(|| Path::new("."));
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = dir.join(tmp_name);
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(FileFingerprint::from_path(path))
}

/// Truncates `s` on a UTF-8 character boundary to at most `max_bytes`.
#[must_use]
pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
