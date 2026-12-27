// SPDX-License-Identifier: MIT

use kylver_shell_core::ShellAction;
use kylver_tokens::hdr::{
    ClearableF32, HdrContentPatch, HdrMetadataMode, HdrPatchField, HdrPreset, InverseToneMapMode,
    OutputBpc, OutputHdrPatch, OutputPatchField, SdrEotfMode, SdrGamutMapping, SdrPatchField,
    SdrToHdrPatch, SurfaceColorOverride, ToneMapOperator,
};

use super::state::{HdrControlRow, HdrPopoverState, HdrPopoverTab};

fn encode_window_patch(
    sdr: Option<&SdrToHdrPatch>,
    hdr: Option<&HdrContentPatch>,
) -> Option<String> {
    let mut map = serde_json::Map::new();
    if let Some(sdr) = sdr {
        map.insert("sdr".to_owned(), serde_json::to_value(sdr).ok()?);
    }
    if let Some(hdr) = hdr {
        map.insert("hdr".to_owned(), serde_json::to_value(hdr).ok()?);
    }
    serde_json::to_string(&serde_json::Value::Object(map)).ok()
}

pub(super) const TONE_MAPS: [ToneMapOperator; 4] = [
    ToneMapOperator::Passthrough,
    ToneMapOperator::Bt2390Eetf,
    ToneMapOperator::SplineRolloff,
    ToneMapOperator::HardClip,
];

pub(super) const COLOR_OVERRIDES: [SurfaceColorOverride; 4] = [
    SurfaceColorOverride::Auto,
    SurfaceColorOverride::ForceSdr,
    SurfaceColorOverride::ForceHdrPqBt2020,
    SurfaceColorOverride::ForceHdrScRgb,
];

pub(super) const GAMUTS: [SdrGamutMapping; 3] = [
    SdrGamutMapping::AccurateRec709,
    SdrGamutMapping::ExpandedP3,
    SdrGamutMapping::VividBt2020,
];

pub(super) const ITM_MODES: [InverseToneMapMode; 3] = [
    InverseToneMapMode::Off,
    InverseToneMapMode::HighlightRollout,
    InverseToneMapMode::AutoHdr,
];

pub(super) const METADATA_MODES: [HdrMetadataMode; 2] =
    [HdrMetadataMode::AutoEdid, HdrMetadataMode::Manual];

pub(super) const OUTPUT_BPCS: [OutputBpc; 3] =
    [OutputBpc::Auto, OutputBpc::Bpc10, OutputBpc::Bpc12];

impl HdrPopoverState {
    #[must_use]
    pub fn visible_rows(&self) -> Vec<HdrControlRow> {
        use HdrControlRow::*;
        match self.active_tab {
            HdrPopoverTab::Output => {
                let mut rows = vec![OutputHdrEnabled, OutputDimmer, LinkDesktopWhite];
                if !self.snapshot.output_config.link_desktop_to_sdr_default {
                    rows.push(DesktopWhite);
                }
                rows.extend([
                    PeakLuminance,
                    MaxFall,
                    MinLuminance,
                    OutputPeakCap,
                    MetadataMode,
                    OutputBpc,
                    ForceHdrCapable,
                ]);
                rows
            }
            HdrPopoverTab::Window if self.snapshot.target_content_is_hdr => {
                let mut rows = vec![ExposureEv, TargetPeakNits, ToneMap];
                if self.snapshot.resolved_window.hdr.tone_map == ToneMapOperator::SplineRolloff {
                    rows.push(RolloffKnee);
                }
                rows.extend([MidtoneGamma, HdrBlackLevel, HdrSaturation, AdvancedToggle]);
                if self.advanced_expanded {
                    rows.extend([SourceMaxNitsOverride, ColorOverride]);
                }
                rows
            }
            HdrPopoverTab::Window if !self.snapshot.output_hdr_enabled => Vec::new(),
            HdrPopoverTab::Window => {
                let sdr = &self.snapshot.resolved_window.sdr;
                let mut rows = vec![SdrWhiteNits, SdrEotf];
                if matches!(sdr.eotf, SdrEotfMode::Custom { .. }) {
                    rows.push(SdrCustomGamma);
                }
                rows.extend([SdrContrast, SdrBlackLevel, SdrSaturation, GamutMapping]);
                if sdr.gamut_mapping != SdrGamutMapping::AccurateRec709 {
                    rows.push(GamutExpansion);
                }
                rows.push(InverseToneMap);
                if sdr.inverse_tone_map != InverseToneMapMode::Off {
                    rows.extend([ItmPeakNits, ItmKnee]);
                }
                if sdr.inverse_tone_map == InverseToneMapMode::AutoHdr {
                    rows.push(ItmStrength);
                }
                rows
            }
        }
    }

    pub(super) fn emit_sdr_patch(&mut self, patch: SdrToHdrPatch) {
        self.save_button_focused = false;
        let Some(window_id) = self.snapshot.target_window_id else {
            return;
        };
        if let Some(patch_json) = encode_window_patch(Some(&patch), None) {
            self.push_action(ShellAction::SetWindowHdr {
                window_id,
                patch_json,
            });
        }
    }

    pub(super) fn emit_hdr_patch(&mut self, patch: HdrContentPatch) {
        self.save_button_focused = false;
        let Some(window_id) = self.snapshot.target_window_id else {
            return;
        };
        if let Some(patch_json) = encode_window_patch(None, Some(&patch)) {
            self.push_action(ShellAction::SetWindowHdr {
                window_id,
                patch_json,
            });
        }
    }

    pub(super) fn emit_output_patch(&mut self, patch: OutputHdrPatch) {
        self.save_button_focused = false;
        let output_name = self.snapshot.output_name.clone();
        if output_name.is_empty() {
            return;
        }
        if let Ok(patch_json) = serde_json::to_string(&patch) {
            self.push_action(ShellAction::SetOutputHdr {
                output_name,
                patch_json,
            });
        }
    }

    pub(super) fn apply_preset(&mut self, preset: &HdrPreset) {
        self.save_button_focused = false;
        let Some(window_id) = self.snapshot.target_window_id else {
            return;
        };
        let defaults = kylver_tokens::hdr::HdrDefaultsConfig::default();
        preset
            .sdr
            .apply_to(&mut self.snapshot.resolved_window.sdr, &defaults.sdr);
        preset
            .hdr
            .apply_to(&mut self.snapshot.resolved_window.hdr, &defaults.hdr);
        self.snapshot.overridden_fields.sdr_bits = preset.sdr.set_field_bits();
        self.snapshot.overridden_fields.hdr_bits = preset.hdr.set_field_bits();
        self.measured_card_rect = None;
        if let Some(patch_json) = encode_window_patch(
            (!preset.sdr.is_empty()).then_some(&preset.sdr),
            (!preset.hdr.is_empty()).then_some(&preset.hdr),
        ) {
            self.push_action(ShellAction::SetWindowHdr {
                window_id,
                patch_json,
            });
        }
    }

    pub(super) fn toggle_output_hdr(&mut self, enabled: bool) {
        self.save_button_focused = false;
        if enabled
            && !self.snapshot.output_hdr_capable
            && !self.snapshot.output_config.force_hdr_capable
        {
            return;
        }
        let output_name = self.snapshot.output_name.clone();
        if output_name.is_empty() {
            return;
        }
        self.snapshot.output_hdr_enabled = enabled;
        self.measured_card_rect = None;
        self.push_action(ShellAction::SetOutputHdrEnabled {
            output_name,
            enabled,
        });
    }

    pub(super) fn toggle_link_desktop_white(&mut self) {
        let next = !self.snapshot.output_config.link_desktop_to_sdr_default;
        self.snapshot.output_config.link_desktop_to_sdr_default = next;
        self.measured_card_rect = None;
        self.emit_output_patch(OutputHdrPatch {
            link_desktop_to_sdr_default: Some(next),
            ..OutputHdrPatch::default()
        });
    }

    pub(super) fn toggle_force_hdr_capable(&mut self) {
        let next = !self.snapshot.output_config.force_hdr_capable;
        self.snapshot.output_config.force_hdr_capable = next;
        self.emit_output_patch(OutputHdrPatch {
            force_hdr_capable: Some(next),
            ..OutputHdrPatch::default()
        });
    }

    pub(super) fn confirm_revert(&mut self, keep: bool) {
        let output_name = self
            .snapshot
            .revert_pending
            .as_ref()
            .map(|p| p.output_name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.snapshot.output_name.clone());
        if output_name.is_empty() {
            return;
        }
        self.push_action(ShellAction::ConfirmOutputHdr { output_name, keep });
    }

    pub(super) fn reset_window(&mut self, delete_saved: bool) -> bool {
        let Some(window_id) = self.snapshot.target_window_id else {
            return false;
        };
        if delete_saved && !self.snapshot.can_delete_saved_rule {
            return false;
        }
        self.clear_save_menu_state();
        self.push_action(ShellAction::ResetWindowHdr {
            window_id,
            delete_saved,
        });
        true
    }

    pub(super) fn can_save_scope(&self, scope: &str, output_scoped: bool) -> bool {
        if self.snapshot.target_window_id.is_none() {
            return false;
        }
        let avail = self.snapshot.save_scope_availability;
        let has_app = !self.snapshot.target_app_id.trim().is_empty();
        let has_title = !self.snapshot.target_window_title.trim().is_empty();
        match (scope, output_scoped) {
            ("app", false) => avail.app_global && has_app,
            ("app", true) => avail.app_output && has_app,
            ("window", false) => avail.window_global && (has_app || has_title),
            ("window", true) => avail.window_output && (has_app || has_title),
            _ => false,
        }
    }

    pub(super) fn save_window_hdr(&mut self, scope: &str, output_scoped: bool) -> bool {
        let Some(window_id) = self.snapshot.target_window_id else {
            return false;
        };
        if !self.can_save_scope(scope, output_scoped) {
            return false;
        }
        let label = match scope {
            "app" => self.snapshot.target_app_id.clone(),
            _ if !self.snapshot.target_window_title.trim().is_empty() => {
                self.snapshot.target_window_title.clone()
            }
            _ => self.snapshot.target_app_id.clone(),
        };
        self.clear_save_menu_state();
        self.measured_card_rect = None;
        self.push_action(ShellAction::SaveWindowHdr {
            window_id,
            scope: scope.to_owned(),
            label,
            output_scoped,
        });
        true
    }

    pub(super) fn save_for_app_shortcut(&mut self) -> bool {
        self.save_window_hdr("app", false)
    }

    pub(super) fn is_row_overridden(&self, row: HdrControlRow) -> bool {
        let mask = self.snapshot.overridden_fields;
        let cfg = &self.snapshot.output_config;
        if let Some(field) = hdr_patch_field_for_row(row) {
            return mask.is_hdr_overridden(field);
        }
        if let Some(field) = sdr_patch_field_for_row(row) {
            return mask.is_sdr_overridden(field);
        }
        match row {
            HdrControlRow::PeakLuminance => {
                matches!(cfg.peak_luminance_nits, ClearableF32::Value(_))
            }
            HdrControlRow::MaxFall => {
                matches!(cfg.max_frame_avg_luminance_nits, ClearableF32::Value(_))
            }
            HdrControlRow::MinLuminance => matches!(cfg.min_luminance_nits, ClearableF32::Value(_)),
            HdrControlRow::OutputPeakCap => {
                matches!(cfg.output_max_nits_clamp, ClearableF32::Value(_))
            }
            HdrControlRow::OutputDimmer => (cfg.global_hdr_luminance_scale - 1.0).abs() > 0.001,
            HdrControlRow::MetadataMode => cfg.hdr_metadata_mode != HdrMetadataMode::AutoEdid,
            HdrControlRow::OutputBpc => cfg.output_bpc != OutputBpc::Auto,
            HdrControlRow::DesktopWhite => !cfg.link_desktop_to_sdr_default,
            _ => false,
        }
    }

    pub(super) fn clear_focused_row(&mut self) -> bool {
        self.focused_row.is_some_and(|row| self.clear_row(row))
    }

    pub(super) fn clear_row(&mut self, row: HdrControlRow) -> bool {
        self.save_button_focused = false;
        if let Some(field) = hdr_patch_field_for_row(row) {
            self.snapshot
                .overridden_fields
                .set_hdr_overridden(field, false);
            self.emit_hdr_patch(HdrContentPatch {
                clear_fields: vec![field],
                ..HdrContentPatch::default()
            });
            return true;
        }
        if let Some(field) = sdr_patch_field_for_row(row) {
            self.snapshot
                .overridden_fields
                .set_sdr_overridden(field, false);
            self.emit_sdr_patch(SdrToHdrPatch {
                clear_fields: vec![field],
                ..SdrToHdrPatch::default()
            });
            return true;
        }
        let output_field = match row {
            HdrControlRow::PeakLuminance => Some(OutputPatchField::PeakLuminanceNits),
            HdrControlRow::MaxFall => Some(OutputPatchField::MaxFrameAvgLuminanceNits),
            HdrControlRow::MinLuminance => Some(OutputPatchField::MinLuminanceNits),
            HdrControlRow::OutputPeakCap => Some(OutputPatchField::OutputMaxNitsClamp),
            HdrControlRow::OutputDimmer => Some(OutputPatchField::GlobalHdrLuminanceScale),
            HdrControlRow::DesktopWhite => Some(OutputPatchField::DesktopSdrWhiteNits),
            HdrControlRow::MetadataMode => Some(OutputPatchField::HdrMetadataMode),
            HdrControlRow::OutputBpc => Some(OutputPatchField::OutputBpc),
            _ => None,
        };
        if let Some(field) = output_field {
            self.emit_output_patch(OutputHdrPatch {
                clear_fields: vec![field],
                ..OutputHdrPatch::default()
            });
            return true;
        }
        false
    }

    pub(super) fn activate_focused_row(&mut self) -> bool {
        match self.focused_row {
            Some(HdrControlRow::AdvancedToggle) => {
                self.toggle_advanced();
                true
            }
            Some(HdrControlRow::OutputHdrEnabled) => {
                self.toggle_output_hdr(!self.snapshot.output_hdr_enabled);
                true
            }
            Some(HdrControlRow::LinkDesktopWhite) => {
                self.toggle_link_desktop_white();
                true
            }
            Some(HdrControlRow::ForceHdrCapable) => {
                self.toggle_force_hdr_capable();
                true
            }
            _ => false,
        }
    }
}

impl HdrControlRow {
    pub(super) const fn element_key(self) -> &'static str {
        use HdrControlRow::*;
        match self {
            ExposureEv => "hdr-exposure-ev-row",
            TargetPeakNits => "hdr-target-peak-row",
            ToneMap => "hdr-tone-map-row",
            RolloffKnee => "hdr-rolloff-knee-row",
            MidtoneGamma => "hdr-midtone-gamma-row",
            HdrBlackLevel => "hdr-black-floor-row",
            HdrSaturation => "hdr-saturation-row",
            AdvancedToggle => "hdr-advanced-toggle",
            SourceMaxNitsOverride => "hdr-source-max-nits-row",
            ColorOverride => "hdr-color-override-row",
            SdrWhiteNits => "sdr-white-nits-row",
            SdrEotf => "sdr-eotf-row",
            SdrCustomGamma => "sdr-custom-gamma-row",
            SdrContrast => "sdr-contrast-row",
            SdrBlackLevel => "sdr-black-level-row",
            SdrSaturation => "sdr-saturation-row",
            GamutMapping => "sdr-gamut-row",
            GamutExpansion => "sdr-gamut-expansion-row",
            InverseToneMap => "sdr-itm-row",
            ItmPeakNits => "sdr-itm-peak-row",
            ItmKnee => "sdr-itm-knee-row",
            ItmStrength => "sdr-itm-strength-row",
            OutputHdrEnabled => "hdr-output-enabled-row",
            OutputDimmer => "hdr-output-dimmer-row",
            LinkDesktopWhite => "hdr-link-desktop-row",
            DesktopWhite => "hdr-desktop-white-row",
            PeakLuminance => "hdr-cal-peak-row",
            MaxFall => "hdr-cal-maxfall-row",
            MinLuminance => "hdr-cal-min-row",
            OutputPeakCap => "hdr-output-peak-cap-row",
            MetadataMode => "hdr-metadata-mode-row",
            OutputBpc => "hdr-output-bpc-row",
            ForceHdrCapable => "hdr-force-capable-row",
        }
    }
}

pub(super) const fn eotf_index(eotf: SdrEotfMode) -> usize {
    match eotf {
        SdrEotfMode::SrgbPiecewise => 0,
        SdrEotfMode::Gamma22 => 1,
        SdrEotfMode::Gamma24 | SdrEotfMode::Bt1886 { .. } => 2,
        SdrEotfMode::Custom { .. } => 3,
    }
}

const fn hdr_patch_field_for_row(row: HdrControlRow) -> Option<HdrPatchField> {
    match row {
        HdrControlRow::ExposureEv => Some(HdrPatchField::ExposureEv),
        HdrControlRow::TargetPeakNits => Some(HdrPatchField::TargetPeakNits),
        HdrControlRow::ToneMap => Some(HdrPatchField::ToneMap),
        HdrControlRow::RolloffKnee => Some(HdrPatchField::RolloffKnee),
        HdrControlRow::MidtoneGamma => Some(HdrPatchField::MidtoneGamma),
        HdrControlRow::HdrBlackLevel => Some(HdrPatchField::BlackLevelOffset),
        HdrControlRow::HdrSaturation => Some(HdrPatchField::Saturation),
        HdrControlRow::SourceMaxNitsOverride => Some(HdrPatchField::SourceMaxNitsOverride),
        HdrControlRow::ColorOverride => Some(HdrPatchField::ColorOverride),
        _ => None,
    }
}

const fn sdr_patch_field_for_row(row: HdrControlRow) -> Option<SdrPatchField> {
    match row {
        HdrControlRow::SdrWhiteNits => Some(SdrPatchField::SdrWhiteNits),
        HdrControlRow::SdrEotf | HdrControlRow::SdrCustomGamma => Some(SdrPatchField::Eotf),
        HdrControlRow::SdrContrast => Some(SdrPatchField::Contrast),
        HdrControlRow::SdrBlackLevel => Some(SdrPatchField::BlackLevelOffset),
        HdrControlRow::SdrSaturation => Some(SdrPatchField::Saturation),
        HdrControlRow::GamutMapping => Some(SdrPatchField::GamutMapping),
        HdrControlRow::GamutExpansion => Some(SdrPatchField::GamutExpansion),
        HdrControlRow::InverseToneMap => Some(SdrPatchField::InverseToneMap),
        HdrControlRow::ItmPeakNits => Some(SdrPatchField::ItmPeakNits),
        HdrControlRow::ItmKnee => Some(SdrPatchField::ItmKnee),
        HdrControlRow::ItmStrength => Some(SdrPatchField::ItmStrength),
        _ => None,
    }
}
