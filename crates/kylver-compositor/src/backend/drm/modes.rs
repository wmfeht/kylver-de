// SPDX-License-Identifier: MIT

//! DRM display mode timing, selection, `monitors.toml` matching, and summary builders.

use std::{cmp::Ordering, collections::HashSet};

use kylver_gpu::TearingPolicy;
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary, VrrMode};
use smithay::reexports::drm::control::{Mode, ModeFlags, ModeTypeFlags};

use super::connectors::DiscoveredConnector;
use crate::monitors::{SavedMonitorConfig, is_internal_connector};

/// Pure DRM display mode descriptor consumed by default mode selection, `monitors.toml`
/// matching, and deduplicated `OutputModeSummary` generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmModeCandidate {
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) refresh_mhz: i32,
    pub(super) preferred: bool,
    pub(super) interlaced: bool,
}

impl DrmModeCandidate {
    pub(super) fn from_drm_mode(mode: &Mode) -> Self {
        let (width, height) = mode.size();
        Self {
            width,
            height,
            refresh_mhz: mode_refresh_mhz(mode),
            preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
            interlaced: mode.flags().contains(ModeFlags::INTERLACE),
        }
    }

    const fn has_non_zero_extent(self) -> bool {
        self.width > 0 && self.height > 0
    }
}

/// Raw DRM timing fields used to derive a millihertz vertical refresh rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ModeTimingSpec {
    pub(super) clock_khz: u32,
    pub(super) htotal: u16,
    pub(super) vtotal: u16,
    pub(super) vscan: u16,
    pub(super) vrefresh: u32,
    pub(super) interlaced: bool,
    pub(super) doublescan: bool,
}

/// Resolution and optional refresh target for matching a DRM connector mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ModeMatchQuery {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) refresh_mhz: Option<u32>,
}

/// Resolved layout, mode, VRR, and tearing attributes used to assemble an [`OutputSummary`].
#[derive(Debug, Clone)]
pub(super) struct OutputSummarySpec {
    pub(super) mode: Mode,
    pub(super) scale_120: u32,
    pub(super) transform: u8,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) enabled: bool,
    pub(super) focused: bool,
    pub(super) mirror_of: Option<String>,
    pub(super) vrr: VrrMode,
    pub(super) tearing: TearingPolicy,
    pub(super) async_flip_capable: bool,
}

pub(super) fn non_empty_str(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(super) fn compute_mode_refresh_mhz(timing: ModeTimingSpec) -> i32 {
    let htotal = u64::from(timing.htotal);
    let vtotal = u64::from(timing.vtotal);
    let clock_khz = u64::from(timing.clock_khz);
    if !has_valid_pixel_clock(htotal, vtotal, clock_khz) {
        return fallback_vrefresh_mhz(timing.vrefresh);
    }

    let denom = htotal * vtotal;
    let mut refresh = (clock_khz * 1_000_000 + denom / 2) / denom;
    if timing.interlaced {
        refresh = refresh.saturating_mul(2);
    }
    if timing.doublescan {
        refresh /= 2;
    }
    if timing.vscan > 1 {
        refresh /= u64::from(timing.vscan);
    }
    refresh.clamp(1_000, i32::MAX as u64) as i32
}

const fn has_valid_pixel_clock(htotal: u64, vtotal: u64, clock_khz: u64) -> bool {
    htotal > 0 && vtotal > 0 && clock_khz > 0
}

fn fallback_vrefresh_mhz(vrefresh: u32) -> i32 {
    i32::try_from(vrefresh)
        .unwrap_or(60)
        .max(1)
        .saturating_mul(1_000)
}

fn native_resolution_sort_key(
    idx: usize,
    mode: &DrmModeCandidate,
) -> (bool, u64, u16, u16, i32, std::cmp::Reverse<usize>) {
    (
        !mode.interlaced,
        u64::from(mode.width) * u64::from(mode.height),
        mode.width,
        mode.height,
        mode.refresh_mhz,
        std::cmp::Reverse(idx),
    )
}

fn pick_native_resolution(modes: &[DrmModeCandidate]) -> Option<(u16, u16)> {
    let has_non_zero = modes.iter().any(|m| m.has_non_zero_extent());
    let is_valid = |mode: &DrmModeCandidate| !has_non_zero || mode.has_non_zero_extent();

    let preferred = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| is_valid(m) && m.preferred)
        .max_by_key(|&(idx, m)| native_resolution_sort_key(idx, m));

    let chosen = preferred.or_else(|| {
        modes
            .iter()
            .enumerate()
            .filter(|(_, m)| is_valid(m))
            .max_by_key(|&(idx, m)| native_resolution_sort_key(idx, m))
    })?;
    Some((chosen.1.width, chosen.1.height))
}

pub(super) fn select_best_mode_index(modes: &[DrmModeCandidate]) -> Option<usize> {
    if modes.is_empty() {
        return None;
    }
    let native_size = pick_native_resolution(modes)?;

    // Among all modes at the native resolution, prefer progressive scanout and the highest
    // vertical refresh rate (e.g. 240 Hz > 144 Hz > 120 Hz > 60 Hz), breaking exact ties by
    // EDID PREFERRED flag and original DRM mode order.
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.width, m.height) == native_size)
        .max_by_key(|&(idx, m)| {
            (
                !m.interlaced,
                m.refresh_mhz,
                m.preferred,
                std::cmp::Reverse(idx),
            )
        })
        .map(|(idx, _)| idx)
}

pub(super) fn select_matching_mode_index(
    modes: &[DrmModeCandidate],
    query: ModeMatchQuery,
) -> Option<usize> {
    let matching: Vec<(usize, &DrmModeCandidate)> = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| u32::from(m.width) == query.width && u32::from(m.height) == query.height)
        .collect();
    if matching.is_empty() {
        return None;
    }

    // Prefer progressive scanout whenever any progressive mode exists at the requested resolution.
    let has_progressive = matching.iter().any(|(_, m)| !m.interlaced);
    let eligible = matching
        .into_iter()
        .filter(|(_, m)| !has_progressive || !m.interlaced);

    if let Some(target_mhz) = query.refresh_mhz {
        let target = i64::from(target_mhz);
        eligible
            .min_by_key(|&(idx, m)| ((i64::from(m.refresh_mhz) - target).abs(), !m.preferred, idx))
            .map(|(idx, _)| idx)
    } else {
        eligible
            .max_by_key(|&(idx, m)| (m.refresh_mhz, m.preferred, std::cmp::Reverse(idx)))
            .map(|(idx, _)| idx)
    }
}

pub(super) fn resolve_mode_index_with_saved(
    modes: &[DrmModeCandidate],
    preferred_idx: usize,
    saved_cfg: Option<&SavedMonitorConfig>,
) -> usize {
    let Some(saved) = saved_cfg else {
        return preferred_idx;
    };

    if let Some((width, height)) = saved.width.zip(saved.height) {
        let query = ModeMatchQuery {
            width,
            height,
            refresh_mhz: saved.refresh_mhz,
        };
        if let Some(idx) = select_matching_mode_index(modes, query) {
            return idx;
        }
    }

    if let Some(idx) = resolve_refresh_only_override(modes, preferred_idx, saved) {
        return idx;
    }

    preferred_idx
}

fn resolve_refresh_only_override(
    modes: &[DrmModeCandidate],
    preferred_idx: usize,
    saved: &SavedMonitorConfig,
) -> Option<usize> {
    if saved.width.is_some() || saved.height.is_some() {
        return None;
    }
    let target_refresh = saved.refresh_mhz?;
    let pref = modes.get(preferred_idx)?;
    let query = ModeMatchQuery {
        width: u32::from(pref.width),
        height: u32::from(pref.height),
        refresh_mhz: Some(target_refresh),
    };
    select_matching_mode_index(modes, query)
}

pub(super) fn build_mode_summaries(
    candidates: &[DrmModeCandidate],
    preferred: DrmModeCandidate,
) -> Vec<OutputModeSummary> {
    let mut summaries = collect_dedup_mode_summaries(candidates);
    let native = NativeModeKey::from_candidate(preferred);
    summaries.sort_by(|a, b| compare_mode_summaries(a, b, native));
    summaries
}

#[derive(Debug, Clone, Copy)]
struct NativeModeKey {
    width: u32,
    height: u32,
    refresh_mhz: u32,
}

impl NativeModeKey {
    fn from_candidate(preferred: DrmModeCandidate) -> Self {
        Self {
            width: u32::from(preferred.width),
            height: u32::from(preferred.height),
            refresh_mhz: clamp_refresh_mhz(preferred.refresh_mhz),
        }
    }
}

fn clamp_refresh_mhz(refresh_mhz: i32) -> u32 {
    u32::try_from(refresh_mhz.max(1_000)).unwrap_or(60_000)
}

fn collect_dedup_mode_summaries(candidates: &[DrmModeCandidate]) -> Vec<OutputModeSummary> {
    let progressive_resolutions: HashSet<(u16, u16)> = candidates
        .iter()
        .filter(|m| m.has_non_zero_extent() && !m.interlaced)
        .map(|m| (m.width, m.height))
        .collect();

    let mut seen: HashSet<(u32, u32, u32)> = HashSet::with_capacity(candidates.len());
    let mut summaries = Vec::with_capacity(candidates.len());

    for candidate in candidates {
        if !candidate.has_non_zero_extent() {
            continue;
        }
        let shadowed_interlaced = candidate.interlaced
            && progressive_resolutions.contains(&(candidate.width, candidate.height));
        if shadowed_interlaced {
            continue;
        }
        let summary = OutputModeSummary {
            width: u32::from(candidate.width),
            height: u32::from(candidate.height),
            refresh_mhz: clamp_refresh_mhz(candidate.refresh_mhz),
        };
        if seen.insert((summary.width, summary.height, summary.refresh_mhz)) {
            summaries.push(summary);
        }
    }

    summaries
}

fn compare_mode_summaries(
    a: &OutputModeSummary,
    b: &OutputModeSummary,
    native: NativeModeKey,
) -> Ordering {
    let a_native = a.width == native.width && a.height == native.height;
    let b_native = b.width == native.width && b.height == native.height;
    let a_pref = a_native && a.refresh_mhz == native.refresh_mhz;
    let b_pref = b_native && b.refresh_mhz == native.refresh_mhz;
    let area_a = u64::from(a.width) * u64::from(a.height);
    let area_b = u64::from(b.width) * u64::from(b.height);

    b_native
        .cmp(&a_native)
        .then_with(|| b_pref.cmp(&a_pref))
        .then_with(|| area_b.cmp(&area_a))
        .then_with(|| b.width.cmp(&a.width))
        .then_with(|| b.height.cmp(&a.height))
        .then_with(|| b.refresh_mhz.cmp(&a.refresh_mhz))
}

pub(super) fn select_best_mode(modes: &[Mode]) -> Option<Mode> {
    let candidates: Vec<DrmModeCandidate> =
        modes.iter().map(DrmModeCandidate::from_drm_mode).collect();
    select_best_mode_index(&candidates).and_then(|idx| modes.get(idx).copied())
}

pub(super) fn mode_refresh_mhz(mode: &Mode) -> i32 {
    let flags = mode.flags();
    compute_mode_refresh_mhz(ModeTimingSpec {
        clock_khz: mode.clock(),
        htotal: mode.hsync().2,
        vtotal: mode.vsync().2,
        vscan: mode.vscan(),
        vrefresh: mode.vrefresh(),
        interlaced: flags.contains(ModeFlags::INTERLACE),
        doublescan: flags.contains(ModeFlags::DBLSCAN),
    })
}

pub(super) fn find_matching_drm_mode(modes: &[Mode], query: ModeMatchQuery) -> Option<Mode> {
    let candidates: Vec<DrmModeCandidate> =
        modes.iter().map(DrmModeCandidate::from_drm_mode).collect();
    select_matching_mode_index(&candidates, query).and_then(|idx| modes.get(idx).copied())
}

pub(super) fn resolve_connector_mode_and_scale(
    disc: &DiscoveredConnector,
    saved_cfg: Option<&SavedMonitorConfig>,
) -> (Mode, u32, u8) {
    let mode = resolve_connector_mode(disc, saved_cfg);
    let scale_120 = saved_cfg
        .and_then(|c| c.scale_120)
        .filter(|&s| (60..=480).contains(&s))
        .unwrap_or(120);
    let transform = saved_cfg.and_then(|c| c.transform).map_or(0, |t| t % 4);
    (mode, scale_120, transform)
}

fn resolve_connector_mode(
    disc: &DiscoveredConnector,
    saved_cfg: Option<&SavedMonitorConfig>,
) -> Mode {
    let candidates: Vec<DrmModeCandidate> = disc
        .available_modes
        .iter()
        .map(DrmModeCandidate::from_drm_mode)
        .collect();
    if let Some(preferred_idx) = disc
        .available_modes
        .iter()
        .position(|m| *m == disc.preferred_mode)
    {
        let resolved_idx = resolve_mode_index_with_saved(&candidates, preferred_idx, saved_cfg);
        return disc
            .available_modes
            .get(resolved_idx)
            .copied()
            .unwrap_or(disc.preferred_mode);
    }
    fallback_match_saved_mode(disc, saved_cfg).unwrap_or(disc.preferred_mode)
}

fn fallback_match_saved_mode(
    disc: &DiscoveredConnector,
    saved_cfg: Option<&SavedMonitorConfig>,
) -> Option<Mode> {
    let saved = saved_cfg?;
    let (width, height) = saved.width.zip(saved.height).or_else(|| {
        saved.refresh_mhz.map(|_| {
            let (pw, ph) = disc.preferred_mode.size();
            (u32::from(pw), u32::from(ph))
        })
    })?;
    find_matching_drm_mode(
        &disc.available_modes,
        ModeMatchQuery {
            width,
            height,
            refresh_mhz: saved.refresh_mhz,
        },
    )
}

/// Converts parsed EDID HDR static luminance fields to `OutputSummary` values:
/// `(edid_max_luminance_nits, edid_max_fall_nits, edid_min_luminance_10000th_nits)`.
#[must_use]
pub(super) fn edid_hdr_luminance_summary(
    caps: &crate::edid::EdidHdrCapabilities,
) -> (Option<u32>, Option<u32>, Option<u32>) {
    let round_pos_u32 = |v: f32| (v.is_finite() && v > 0.0).then(|| v.round() as u32);
    let max_lum = caps.max_luminance_nits().and_then(round_pos_u32);
    let max_fall = caps.max_frame_avg_luminance_nits().and_then(round_pos_u32);
    let min_lum_10000th = caps
        .min_luminance_nits()
        .and_then(|v| (v.is_finite() && v >= 0.0).then(|| (v * 10_000.0).round() as u32));
    (max_lum, max_fall, min_lum_10000th)
}

pub(super) fn build_output_summary_for_connector(
    disc: &DiscoveredConnector,
    spec: OutputSummarySpec,
) -> OutputSummary {
    let (mode_w, mode_h) = spec.mode.size();
    let refresh_mhz = clamp_refresh_mhz(mode_refresh_mhz(&spec.mode));
    let (edid_max_luminance_nits, edid_max_fall_nits, edid_min_luminance_10000th_nits) =
        edid_hdr_luminance_summary(&disc.edid_hdr_caps);
    OutputSummary {
        name: disc.name.clone(),
        width: u32::from(mode_w),
        height: u32::from(mode_h),
        refresh_mhz,
        scale_120: spec.scale_120,
        focused: spec.focused,
        x: spec.x,
        y: spec.y,
        transform: spec.transform,
        physical_width_mm: disc.physical_width_mm,
        physical_height_mm: disc.physical_height_mm,
        internal: is_internal_connector(&disc.name),
        make: disc.make.clone(),
        model: disc.model.clone(),
        serial: disc.serial.clone(),
        description: disc.description.clone(),
        mirror_of: spec.mirror_of,
        enabled: spec.enabled,
        available_modes: disc.mode_summaries(),
        vrr: spec.vrr,
        vrr_capable: disc.vrr_capable,
        vrr_active: false,
        tearing: spec.tearing,
        async_flip_capable: spec.async_flip_capable,
        edid_max_luminance_nits,
        edid_max_fall_nits,
        edid_min_luminance_10000th_nits,
        ..OutputSummary::default()
    }
}
