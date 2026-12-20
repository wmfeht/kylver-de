// SPDX-License-Identifier: MIT

//! Pure 3-tier sparse HDR profile resolver and output calibration invariant enforcement.

use kylver_tokens::hdr::{
    ClearableF32, DEFAULT_DISPLAY_MAX_FALL_NITS, DEFAULT_DISPLAY_MIN_NITS,
    DEFAULT_DISPLAY_PEAK_NITS, DEFAULT_SDR_WHITE_NITS, EffectiveOutputCalibration,
    HdrContentConfig, HdrContentPatch, HdrDefaultsConfig, HdrMetadataMode, HdrRuleSource,
    MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS, MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS,
    MAX_MAX_FALL_NITS, MIN_DESKTOP_SDR_WHITE_NITS, MIN_DISPLAY_MIN_NITS, MIN_GLOBAL_HDR_SCALE,
    MIN_HDR_PEAK_NITS, MIN_MAX_FALL_NITS, OutputBpc, OutputHdrConfig, OverriddenFieldMask,
    ResolvedWindowHdr, SdrToHdrConfig, SdrToHdrPatch, WindowHdrRule,
};

use super::matcher::{WindowMatchInput, find_winning_rule};

/// EDID-seeded inputs for [`effective_output_calibration`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OutputEdidCalibration {
    /// EDID CTA-861 peak luminance in cd/m², if reported.
    pub max_luminance_nits: Option<f32>,
    /// EDID CTA-861 sustained `MaxFALL` in cd/m², if reported.
    pub max_frame_avg_luminance_nits: Option<f32>,
    /// EDID CTA-861 minimum panel black floor in cd/m², if reported.
    pub min_luminance_nits: Option<f32>,
}

/// Live Tier 3 in-memory session override attached to a `WindowId`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionHdrOverride {
    /// Sparse SDR -> HDR session patch (may contain `clear_fields` tombstones).
    pub sdr: SdrToHdrPatch,
    /// Sparse native HDR content session patch (may contain `clear_fields` tombstones).
    pub hdr: HdrContentPatch,
    /// Monotonic in-memory mutation generation for transient dialog inheritance ordering.
    pub session_gen: u64,
    /// Whether live A/B comparison bypass is currently held for this window.
    pub ab_compare_bypass: bool,
}

/// Computes post-invariant effective output calibration from `OutputHdrConfig`, `[defaults]`, and
/// optional EDID CTA-861 luminance measurements.
///
/// Enforces:
/// - `global_hdr_luminance_scale` in `0.25..=1.00`
/// - `desktop_sdr_white_nits` in `80.0..=600.0` (linked to default SDR white when configured)
/// - `effective_peak_nits = min(peak, clamp).max(100.0)`
/// - `min_luminance_nits` in `0.0..=(effective_peak_nits - 1.0)`
/// - `max_frame_avg_luminance_nits <= effective_peak_nits`
#[must_use]
pub fn effective_output_calibration(
    defaults: &HdrDefaultsConfig,
    output_cfg: Option<&OutputHdrConfig>,
    edid: OutputEdidCalibration,
) -> EffectiveOutputCalibration {
    let raw_peak = finite_opt(output_cfg.and_then(|c| c.peak_luminance_nits.as_option()))
        .or_else(|| finite_opt(edid.max_luminance_nits))
        .unwrap_or(DEFAULT_DISPLAY_PEAK_NITS)
        .clamp(MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);

    let peak_cap = finite_opt(output_cfg.and_then(|c| c.output_max_nits_clamp.as_option()))
        .map(|cap| cap.clamp(MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS));
    let effective_peak = peak_cap
        .map_or(raw_peak, |cap| raw_peak.min(cap))
        .clamp(MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);

    let min_lum = finite_opt(output_cfg.and_then(|c| c.min_luminance_nits.as_option()))
        .or_else(|| finite_opt(edid.min_luminance_nits))
        .unwrap_or(DEFAULT_DISPLAY_MIN_NITS)
        .clamp(MIN_DISPLAY_MIN_NITS, MAX_DISPLAY_MIN_NITS)
        .min((effective_peak - 1.0).max(0.0))
        .max(0.0);

    let max_fall = finite_opt(output_cfg.and_then(|c| c.max_frame_avg_luminance_nits.as_option()))
        .or_else(|| finite_opt(edid.max_frame_avg_luminance_nits))
        .unwrap_or(DEFAULT_DISPLAY_MAX_FALL_NITS)
        .clamp(MIN_MAX_FALL_NITS, MAX_MAX_FALL_NITS)
        .min(effective_peak);

    let (sdr_default, _) = resolve_output_defaults(defaults, output_cfg);
    let link_desktop = output_cfg.is_none_or(|c| c.link_desktop_to_sdr_default);
    let safe_sdr_white = finite_or(sdr_default.sdr_white_nits, DEFAULT_SDR_WHITE_NITS);
    let raw_desktop_white = if link_desktop {
        safe_sdr_white
    } else {
        output_cfg.map_or(safe_sdr_white, |c| c.desktop_sdr_white_nits)
    };
    let desktop_sdr_white = finite_or(raw_desktop_white, safe_sdr_white)
        .clamp(MIN_DESKTOP_SDR_WHITE_NITS, MAX_DESKTOP_SDR_WHITE_NITS);

    let global_scale = output_cfg
        .map(|c| finite_or(c.global_hdr_luminance_scale, 1.0))
        .unwrap_or(1.0)
        .clamp(MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE);

    EffectiveOutputCalibration {
        peak_luminance_nits: raw_peak,
        effective_peak_nits: effective_peak,
        max_frame_avg_luminance_nits: max_fall,
        min_luminance_nits: min_lum,
        global_hdr_luminance_scale: global_scale,
        desktop_sdr_white_nits: desktop_sdr_white,
        hdr_metadata_mode: output_cfg.map_or(HdrMetadataMode::AutoEdid, |c| c.hdr_metadata_mode),
        output_bpc: output_cfg.map_or(OutputBpc::Auto, |c| c.output_bpc),
        force_hdr_capable: output_cfg.is_some_and(|c| c.force_hdr_capable),
    }
}

/// Resolves Tier 1 Output Defaults by overlaying `output_cfg`'s `sdr_defaults`/`hdr_defaults`
/// (ignoring any `clear_fields` tombstones) onto global `[defaults]`.
#[must_use]
pub fn resolve_output_defaults(
    defaults: &HdrDefaultsConfig,
    output_cfg: Option<&OutputHdrConfig>,
) -> (SdrToHdrConfig, HdrContentConfig) {
    let mut sdr = defaults.sdr;
    let mut hdr = defaults.hdr;
    if let Some(cfg) = output_cfg {
        let mut sdr_patch = cfg.sdr_defaults.clone();
        sdr_patch.clear_fields.clear();
        sdr_patch.apply_to(&mut sdr, &defaults.sdr);

        let mut hdr_patch = cfg.hdr_defaults.clone();
        hdr_patch.clear_fields.clear();
        hdr_patch.apply_to(&mut hdr, &defaults.hdr);
    }
    enforce_sdr_invariants(&mut sdr);
    (sdr, hdr)
}

/// Resolves a `(window, rendering_output)` pair through the pure 3-tier cascade (Tier 1 Output
/// Default -> single winning Tier 2 6-tier rule -> Tier 3 live session override honoring
/// `clear_fields` tombstones directly back to Tier 1 Output Default).
#[must_use]
pub fn resolve_window_hdr(
    defaults: &HdrDefaultsConfig,
    output_cfg: Option<&OutputHdrConfig>,
    calibration: EffectiveOutputCalibration,
    rules: &[WindowHdrRule],
    input: WindowMatchInput<'_>,
    session_override: Option<&SessionHdrOverride>,
) -> ResolvedWindowHdr {
    let (tier1_sdr, tier1_hdr) = resolve_output_defaults(defaults, output_cfg);
    let mut sdr = tier1_sdr;
    let mut hdr = tier1_hdr;
    let mut mask = OverriddenFieldMask::default();
    let mut source = HdrRuleSource::OutputDefault;
    let mut matched_rule_id = None;
    let mut matched_rule_label = None;

    if let Some((_, rule, _)) = find_winning_rule(rules, input) {
        apply_tier2_rule(&mut sdr, &mut hdr, &mut mask, rule, &tier1_sdr, &tier1_hdr);
        source = HdrRuleSource::SavedRule;
        matched_rule_id = Some(rule.id.clone());
        matched_rule_label = (!rule.label.is_empty()).then(|| rule.label.clone());
    }

    let mut effective_session_gen = None;
    let mut ab_compare_bypass = false;
    if let Some(session) = session_override {
        apply_tier3_session(
            &mut sdr, &mut hdr, &mut mask, session, &tier1_sdr, &tier1_hdr,
        );
        if !session.sdr.is_empty() || !session.hdr.is_empty() {
            source = HdrRuleSource::SessionOverride;
            effective_session_gen = Some(session.session_gen);
        }
        ab_compare_bypass = session.ab_compare_bypass;
    }

    enforce_sdr_invariants(&mut sdr);
    let effective_peak_nits = enforce_hdr_invariants(&mut hdr, calibration);

    ResolvedWindowHdr {
        sdr,
        hdr,
        source,
        matched_rule_id,
        matched_rule_label,
        overridden_fields: mask,
        ab_compare_bypass,
        effective_peak_nits,
        effective_session_gen,
    }
}

/// Applies a Tier 3 sparse `session_override` on top of an already-resolved base profile (for
/// example, an inheriting transient dialog's ancestor profile), reverting tombstoned
/// `clear_fields` back to `tier1_sdr` / `tier1_hdr`.
#[must_use]
pub fn overlay_session_override(
    mut base: ResolvedWindowHdr,
    tier1_sdr: &SdrToHdrConfig,
    tier1_hdr: &HdrContentConfig,
    calibration: EffectiveOutputCalibration,
    session: &SessionHdrOverride,
) -> ResolvedWindowHdr {
    apply_tier3_session(
        &mut base.sdr,
        &mut base.hdr,
        &mut base.overridden_fields,
        session,
        tier1_sdr,
        tier1_hdr,
    );
    if !session.sdr.is_empty() || !session.hdr.is_empty() {
        base.source = HdrRuleSource::SessionOverride;
        base.effective_session_gen = Some(session.session_gen);
    }
    base.ab_compare_bypass |= session.ab_compare_bypass;
    enforce_sdr_invariants(&mut base.sdr);
    base.effective_peak_nits = enforce_hdr_invariants(&mut base.hdr, calibration);
    base
}

fn apply_tier2_rule(
    sdr: &mut SdrToHdrConfig,
    hdr: &mut HdrContentConfig,
    mask: &mut OverriddenFieldMask,
    rule: &WindowHdrRule,
    tier1_sdr: &SdrToHdrConfig,
    tier1_hdr: &HdrContentConfig,
) {
    let mut sdr_patch = rule.sdr.clone();
    sdr_patch.clear_fields.clear();
    sdr_patch.apply_to(sdr, tier1_sdr);
    mask.sdr_bits |= sdr_patch.set_field_bits();

    let mut hdr_patch = rule.hdr.clone();
    hdr_patch.clear_fields.clear();
    hdr_patch.apply_to(hdr, tier1_hdr);
    mask.hdr_bits |= hdr_patch.set_field_bits();
}

fn apply_tier3_session(
    sdr: &mut SdrToHdrConfig,
    hdr: &mut HdrContentConfig,
    mask: &mut OverriddenFieldMask,
    session: &SessionHdrOverride,
    tier1_sdr: &SdrToHdrConfig,
    tier1_hdr: &HdrContentConfig,
) {
    session.sdr.apply_to(sdr, tier1_sdr);
    for &field in &session.sdr.clear_fields {
        mask.set_sdr_overridden(field, false);
    }
    let sdr_set = session.sdr.set_field_bits();
    mask.sdr_bits |= sdr_set;
    mask.session_sdr_bits |= sdr_set;

    session.hdr.apply_to(hdr, tier1_hdr);
    for &field in &session.hdr.clear_fields {
        mask.set_hdr_overridden(field, false);
    }
    let hdr_set = session.hdr.set_field_bits();
    mask.hdr_bits |= hdr_set;
    mask.session_hdr_bits |= hdr_set;
}

fn enforce_sdr_invariants(sdr: &mut SdrToHdrConfig) {
    sdr.itm_peak_nits = sdr.itm_peak_nits.max(sdr.sdr_white_nits);
}

fn enforce_hdr_invariants(
    hdr: &mut HdrContentConfig,
    calibration: EffectiveOutputCalibration,
) -> f32 {
    let floor = calibration.min_luminance_nits + 10.0;
    match hdr.target_peak_nits {
        ClearableF32::Auto => calibration.effective_peak_nits.max(floor),
        ClearableF32::Value(v) => {
            let clamped = finite_or(v, calibration.effective_peak_nits)
                .clamp(MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS)
                .max(floor);
            hdr.target_peak_nits = ClearableF32::Value(clamped);
            clamped
        }
    }
}

fn finite_opt(value: Option<f32>) -> Option<f32> {
    value.filter(|v| v.is_finite())
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}
