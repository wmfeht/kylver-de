// SPDX-License-Identifier: MIT

//! Keyboard stepping and optimistic state setters for [`HdrPopoverState`].

use kylver_tokens::hdr::{
    ClearableF32, DEFAULT_DISPLAY_MAX_FALL_NITS, DEFAULT_DISPLAY_MIN_NITS,
    DEFAULT_DISPLAY_PEAK_NITS, HdrContentPatch, HdrMetadataMode, HdrPatchField, InverseToneMapMode,
    MAX_BLACK_LEVEL_OFFSET, MAX_CUSTOM_GAMMA, MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS,
    MAX_EXPOSURE_EV, MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS, MAX_MAX_FALL_NITS, MAX_MIDTONE_GAMMA,
    MAX_ROLLOFF_KNEE, MAX_SATURATION, MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET,
    MIN_CUSTOM_GAMMA, MIN_DESKTOP_SDR_WHITE_NITS, MIN_DISPLAY_MIN_NITS, MIN_EXPOSURE_EV,
    MIN_GLOBAL_HDR_SCALE, MIN_HDR_PEAK_NITS, MIN_MAX_FALL_NITS, MIN_MIDTONE_GAMMA,
    MIN_ROLLOFF_KNEE, MIN_SATURATION, MIN_SDR_CONTRAST, MIN_SDR_WHITE_NITS, OutputBpc,
    OutputHdrPatch, SdrEotfMode, SdrGamutMapping, SdrPatchField, SdrToHdrPatch,
    SurfaceColorOverride, ToneMapOperator,
};
use rune::Mods;

use super::adjust::{
    COLOR_OVERRIDES, GAMUTS, ITM_MODES, METADATA_MODES, OUTPUT_BPCS, TONE_MAPS, eotf_index,
};
use super::state::{HdrControlRow, HdrPopoverState};

fn step_scale(base: f32, fine: f32, coarse: f32, mods: Mods) -> f32 {
    if mods.shift {
        fine
    } else if mods.ctrl {
        coarse
    } else {
        base
    }
}

fn cycle_index(len: usize, current: usize, dir: f32) -> usize {
    if len == 0 {
        return 0;
    }
    let delta = if dir < 0.0 { -1_isize } else { 1_isize };
    (current as isize + delta).rem_euclid(len as isize) as usize
}

macro_rules! hdr_setter {
    ($fn_name:ident, $field:ident, $variant:ident, $ty:ty $(, $invalidate:expr)?) => {
        pub(super) fn $fn_name(&mut self, value: $ty) {
            self.snapshot.resolved_window.hdr.$field = value;
            self.snapshot
                .overridden_fields
                .set_hdr_overridden(HdrPatchField::$variant, true);
            $( let _ = $invalidate; self.measured_card_rect = None; )?
            self.emit_hdr_patch(HdrContentPatch {
                $field: Some(value),
                ..HdrContentPatch::default()
            });
        }
    };
}

macro_rules! sdr_setter {
    ($fn_name:ident, $field:ident, $variant:ident, $ty:ty $(, $invalidate:expr)?) => {
        pub(super) fn $fn_name(&mut self, value: $ty) {
            self.snapshot.resolved_window.sdr.$field = value;
            self.snapshot
                .overridden_fields
                .set_sdr_overridden(SdrPatchField::$variant, true);
            $( let _ = $invalidate; self.measured_card_rect = None; )?
            self.emit_sdr_patch(SdrToHdrPatch {
                $field: Some(value),
                ..SdrToHdrPatch::default()
            });
        }
    };
}

macro_rules! output_setter {
    ($fn_name:ident, $field:ident, $ty:ty) => {
        pub(super) fn $fn_name(&mut self, value: $ty) {
            self.snapshot.output_config.$field = value;
            self.emit_output_patch(OutputHdrPatch {
                $field: Some(value),
                ..OutputHdrPatch::default()
            });
        }
    };
}

impl HdrPopoverState {
    pub(super) fn adjust_focused(&mut self, dir: f32, mods: Mods) -> bool {
        let Some(row) = self.focused_row else {
            return false;
        };
        if self.adjust_hdr_row(row, dir, mods) || self.adjust_sdr_row(row, dir, mods) {
            return true;
        }
        self.adjust_output_row(row, dir, mods)
    }

    fn adjust_hdr_row(&mut self, row: HdrControlRow, dir: f32, mods: Mods) -> bool {
        use HdrControlRow::*;
        let hdr = self.snapshot.resolved_window.hdr;
        match row {
            ExposureEv => {
                let v = (hdr.exposure_ev + dir * step_scale(0.05, 0.01, 0.25, mods))
                    .clamp(MIN_EXPOSURE_EV, MAX_EXPOSURE_EV);
                self.set_hdr_exposure(v);
            }
            TargetPeakNits => {
                let cur = hdr
                    .target_peak_nits
                    .as_option()
                    .unwrap_or(self.snapshot.output_calibration.effective_peak_nits);
                let v = (cur + dir * step_scale(50.0, 10.0, 200.0, mods))
                    .clamp(MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);
                self.set_hdr_target_peak(ClearableF32::Value(v));
            }
            ToneMap => {
                let idx = TONE_MAPS
                    .iter()
                    .position(|&m| m == hdr.tone_map)
                    .unwrap_or(1);
                self.set_hdr_tone_map(TONE_MAPS[cycle_index(TONE_MAPS.len(), idx, dir)]);
            }
            RolloffKnee => {
                let v = (hdr.rolloff_knee + dir * step_scale(0.02, 0.01, 0.05, mods))
                    .clamp(MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE);
                self.set_hdr_rolloff_knee(v);
            }
            MidtoneGamma => {
                let v = (hdr.midtone_gamma + dir * step_scale(0.02, 0.01, 0.1, mods))
                    .clamp(MIN_MIDTONE_GAMMA, MAX_MIDTONE_GAMMA);
                self.set_hdr_midtone_gamma(v);
            }
            HdrBlackLevel => {
                let v = (hdr.black_level_offset + dir * step_scale(0.002, 0.001, 0.005, mods))
                    .clamp(MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET);
                self.set_hdr_black_level(v);
            }
            HdrSaturation => {
                let v = (hdr.saturation + dir * step_scale(0.05, 0.01, 0.15, mods))
                    .clamp(MIN_SATURATION, MAX_SATURATION);
                self.set_hdr_saturation(v);
            }
            SourceMaxNitsOverride => {
                let cur = hdr
                    .source_max_nits_override
                    .as_option()
                    .unwrap_or(DEFAULT_DISPLAY_PEAK_NITS);
                let v = (cur + dir * step_scale(50.0, 10.0, 200.0, mods))
                    .clamp(MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);
                self.set_hdr_source_max(ClearableF32::Value(v));
            }
            ColorOverride => {
                let idx = COLOR_OVERRIDES
                    .iter()
                    .position(|&m| m == hdr.color_override)
                    .unwrap_or(0);
                self.set_hdr_color_override(
                    COLOR_OVERRIDES[cycle_index(COLOR_OVERRIDES.len(), idx, dir)],
                );
            }
            _ => return false,
        }
        true
    }

    fn adjust_sdr_row(&mut self, row: HdrControlRow, dir: f32, mods: Mods) -> bool {
        use HdrControlRow::*;
        let sdr = self.snapshot.resolved_window.sdr;
        match row {
            SdrWhiteNits => {
                let v = (sdr.sdr_white_nits + dir * step_scale(10.0, 1.0, 50.0, mods))
                    .clamp(MIN_SDR_WHITE_NITS, MAX_SDR_WHITE_NITS);
                self.set_sdr_white(v);
            }
            SdrEotf => {
                let next = match cycle_index(4, eotf_index(sdr.eotf), dir) {
                    0 => SdrEotfMode::SrgbPiecewise,
                    1 => SdrEotfMode::Gamma22,
                    2 => SdrEotfMode::Gamma24,
                    _ => SdrEotfMode::Custom { gamma: 2.2 },
                };
                self.set_sdr_eotf(next);
            }
            SdrCustomGamma => {
                let cur = match sdr.eotf {
                    SdrEotfMode::Custom { gamma } => gamma,
                    _ => 2.2,
                };
                let v = (cur + dir * step_scale(0.05, 0.01, 0.2, mods))
                    .clamp(MIN_CUSTOM_GAMMA, MAX_CUSTOM_GAMMA);
                self.set_sdr_eotf(SdrEotfMode::Custom { gamma: v });
            }
            SdrContrast => {
                let v = (sdr.contrast + dir * step_scale(0.05, 0.01, 0.15, mods))
                    .clamp(MIN_SDR_CONTRAST, MAX_SDR_CONTRAST);
                self.set_sdr_contrast(v);
            }
            SdrBlackLevel => {
                let v = (sdr.black_level_offset + dir * step_scale(0.002, 0.001, 0.005, mods))
                    .clamp(MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET);
                self.set_sdr_black_level(v);
            }
            SdrSaturation => {
                let v = (sdr.saturation + dir * step_scale(0.05, 0.01, 0.15, mods))
                    .clamp(MIN_SATURATION, MAX_SATURATION);
                self.set_sdr_saturation(v);
            }
            GamutMapping => {
                let idx = GAMUTS
                    .iter()
                    .position(|&g| g == sdr.gamut_mapping)
                    .unwrap_or(0);
                self.set_sdr_gamut(GAMUTS[cycle_index(GAMUTS.len(), idx, dir)]);
            }
            GamutExpansion => {
                let v =
                    (sdr.gamut_expansion + dir * step_scale(0.05, 0.01, 0.2, mods)).clamp(0.0, 1.0);
                self.set_sdr_gamut_expansion(v);
            }
            InverseToneMap => {
                let idx = ITM_MODES
                    .iter()
                    .position(|&m| m == sdr.inverse_tone_map)
                    .unwrap_or(0);
                self.set_sdr_itm(ITM_MODES[cycle_index(ITM_MODES.len(), idx, dir)]);
            }
            ItmPeakNits => {
                let v = (sdr.itm_peak_nits + dir * step_scale(20.0, 5.0, 100.0, mods))
                    .clamp(sdr.sdr_white_nits, 2000.0);
                self.set_sdr_itm_peak(v);
            }
            ItmKnee => {
                let v = (sdr.itm_knee + dir * step_scale(0.02, 0.01, 0.05, mods))
                    .clamp(MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE);
                self.set_sdr_itm_knee(v);
            }
            ItmStrength => {
                let v =
                    (sdr.itm_strength + dir * step_scale(0.05, 0.01, 0.15, mods)).clamp(0.0, 1.0);
                self.set_sdr_itm_strength(v);
            }
            _ => return false,
        }
        true
    }

    fn adjust_output_row(&mut self, row: HdrControlRow, dir: f32, mods: Mods) -> bool {
        use HdrControlRow::*;
        let cfg = &self.snapshot.output_config;
        let (scale, desktop_white, peak_cfg, max_fall_cfg, min_cfg, cap_cfg, meta, bpc) = (
            cfg.global_hdr_luminance_scale,
            cfg.desktop_sdr_white_nits,
            cfg.peak_luminance_nits,
            cfg.max_frame_avg_luminance_nits,
            cfg.min_luminance_nits,
            cfg.output_max_nits_clamp,
            cfg.hdr_metadata_mode,
            cfg.output_bpc,
        );
        let cal_peak = self.snapshot.output_calibration.peak_luminance_nits;
        match row {
            OutputHdrEnabled => self.toggle_output_hdr(dir > 0.0),
            OutputDimmer => {
                let v = (scale + dir * step_scale(0.05, 0.01, 0.15, mods))
                    .clamp(MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE);
                self.set_output_dimmer(v);
            }
            DesktopWhite => {
                let v = (desktop_white + dir * step_scale(10.0, 1.0, 50.0, mods))
                    .clamp(MIN_DESKTOP_SDR_WHITE_NITS, MAX_DESKTOP_SDR_WHITE_NITS);
                self.set_output_desktop_white(v);
            }
            PeakLuminance => {
                let cur = peak_cfg.as_option().unwrap_or(DEFAULT_DISPLAY_PEAK_NITS);
                let v = (cur + dir * step_scale(50.0, 10.0, 200.0, mods))
                    .clamp(200.0, MAX_HDR_PEAK_NITS);
                self.set_output_peak(ClearableF32::Value(v));
            }
            MaxFall => {
                let cur = max_fall_cfg
                    .as_option()
                    .unwrap_or(DEFAULT_DISPLAY_MAX_FALL_NITS);
                let v = (cur + dir * step_scale(25.0, 5.0, 100.0, mods))
                    .clamp(MIN_MAX_FALL_NITS, MAX_MAX_FALL_NITS);
                self.set_output_max_fall(ClearableF32::Value(v));
            }
            MinLuminance => {
                let cur = min_cfg.as_option().unwrap_or(DEFAULT_DISPLAY_MIN_NITS);
                let v = (cur + dir * step_scale(0.01, 0.001, 0.1, mods))
                    .clamp(MIN_DISPLAY_MIN_NITS, MAX_DISPLAY_MIN_NITS);
                self.set_output_min_nits(ClearableF32::Value(v));
            }
            OutputPeakCap => {
                let cur = cap_cfg.as_option().unwrap_or(cal_peak);
                let v = (cur + dir * step_scale(50.0, 10.0, 200.0, mods))
                    .clamp(150.0, MAX_HDR_PEAK_NITS);
                self.set_output_peak_cap(ClearableF32::Value(v));
            }
            MetadataMode => {
                let idx = METADATA_MODES.iter().position(|&m| m == meta).unwrap_or(0);
                self.set_output_metadata_mode(
                    METADATA_MODES[cycle_index(METADATA_MODES.len(), idx, dir)],
                );
            }
            OutputBpc => {
                let idx = OUTPUT_BPCS.iter().position(|&b| b == bpc).unwrap_or(0);
                self.set_output_bpc(OUTPUT_BPCS[cycle_index(OUTPUT_BPCS.len(), idx, dir)]);
            }
            _ => return false,
        }
        true
    }

    hdr_setter!(set_hdr_exposure, exposure_ev, ExposureEv, f32);
    hdr_setter!(
        set_hdr_target_peak,
        target_peak_nits,
        TargetPeakNits,
        ClearableF32
    );
    hdr_setter!(set_hdr_tone_map, tone_map, ToneMap, ToneMapOperator, true);
    hdr_setter!(set_hdr_rolloff_knee, rolloff_knee, RolloffKnee, f32);
    hdr_setter!(set_hdr_midtone_gamma, midtone_gamma, MidtoneGamma, f32);
    hdr_setter!(
        set_hdr_black_level,
        black_level_offset,
        BlackLevelOffset,
        f32
    );
    hdr_setter!(set_hdr_saturation, saturation, Saturation, f32);
    hdr_setter!(
        set_hdr_source_max,
        source_max_nits_override,
        SourceMaxNitsOverride,
        ClearableF32
    );
    hdr_setter!(
        set_hdr_color_override,
        color_override,
        ColorOverride,
        SurfaceColorOverride
    );

    sdr_setter!(set_sdr_white, sdr_white_nits, SdrWhiteNits, f32);
    sdr_setter!(set_sdr_eotf, eotf, Eotf, SdrEotfMode, true);
    sdr_setter!(set_sdr_contrast, contrast, Contrast, f32);
    sdr_setter!(
        set_sdr_black_level,
        black_level_offset,
        BlackLevelOffset,
        f32
    );
    sdr_setter!(set_sdr_saturation, saturation, Saturation, f32);
    sdr_setter!(
        set_sdr_gamut,
        gamut_mapping,
        GamutMapping,
        SdrGamutMapping,
        true
    );
    sdr_setter!(
        set_sdr_gamut_expansion,
        gamut_expansion,
        GamutExpansion,
        f32
    );
    sdr_setter!(
        set_sdr_itm,
        inverse_tone_map,
        InverseToneMap,
        InverseToneMapMode,
        true
    );
    sdr_setter!(set_sdr_itm_peak, itm_peak_nits, ItmPeakNits, f32);
    sdr_setter!(set_sdr_itm_knee, itm_knee, ItmKnee, f32);
    sdr_setter!(set_sdr_itm_strength, itm_strength, ItmStrength, f32);

    output_setter!(set_output_dimmer, global_hdr_luminance_scale, f32);
    output_setter!(set_output_desktop_white, desktop_sdr_white_nits, f32);
    output_setter!(set_output_peak, peak_luminance_nits, ClearableF32);
    output_setter!(
        set_output_max_fall,
        max_frame_avg_luminance_nits,
        ClearableF32
    );
    output_setter!(set_output_min_nits, min_luminance_nits, ClearableF32);
    output_setter!(set_output_peak_cap, output_max_nits_clamp, ClearableF32);
    output_setter!(set_output_metadata_mode, hdr_metadata_mode, HdrMetadataMode);
    output_setter!(set_output_bpc, output_bpc, OutputBpc);
}
