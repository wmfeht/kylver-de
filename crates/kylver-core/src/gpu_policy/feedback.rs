// SPDX-License-Identifier: MIT

use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DmabufFormatPair {
    pub fourcc: u32,
    pub modifier: u64,
}

impl DmabufFormatPair {
    #[must_use]
    pub const fn new(fourcc: u32, modifier: u64) -> Self {
        Self { fourcc, modifier }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackTrancheKind {
    Scanout,
    Fallback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackTranche {
    pub target_device: u64,
    pub kind: FeedbackTrancheKind,
    pub formats: Vec<DmabufFormatPair>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceOverlayState {
    None,
    PromotedToHardwarePlane,
    TransientUnpromoted,
    SustainedOpaqueModal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceFeedbackInput<'a> {
    pub render_device: u64,
    pub output_device: u64,
    pub is_fullscreen: bool,
    pub has_shader_override: bool,
    pub has_active_capture_or_recording: bool,
    pub capture_tap_supported: bool,
    pub in_structural_transition: bool,
    pub overlay_state: SurfaceOverlayState,
    pub render_sampleable_formats: &'a [DmabufFormatPair],
    pub output_primary_plane_formats: &'a [DmabufFormatPair],
    pub default_feedback_fourccs: &'a [u32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceDmabufFeedbackPlan {
    pub main_device: u64,
    pub tranches: Vec<FeedbackTranche>,
    pub use_reverse_copy_for_overlay: bool,
}

impl SurfaceDmabufFeedbackPlan {
    #[must_use]
    pub fn scanout_tranche(&self) -> Option<&FeedbackTranche> {
        self.tranches
            .iter()
            .find(|t| t.kind == FeedbackTrancheKind::Scanout)
    }

    #[must_use]
    pub fn fallback_tranche(&self) -> Option<&FeedbackTranche> {
        self.tranches
            .iter()
            .find(|t| t.kind == FeedbackTrancheKind::Fallback)
    }
}

fn dedup_formats(formats: impl IntoIterator<Item = DmabufFormatPair>) -> Vec<DmabufFormatPair> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for pair in formats {
        if seen.insert(pair) {
            out.push(pair);
        }
    }
    out
}

fn can_advertise_scanout_tranche(input: &SurfaceFeedbackInput<'_>) -> bool {
    input.is_fullscreen
        && !input.has_shader_override
        && (!input.has_active_capture_or_recording || input.capture_tap_supported)
        && !input.in_structural_transition
        && input.overlay_state != SurfaceOverlayState::SustainedOpaqueModal
}

fn primary_scanout_formats(
    output_primary: &[DmabufFormatPair],
    render_sampleable: &[DmabufFormatPair],
) -> Vec<DmabufFormatPair> {
    let allowed: HashSet<DmabufFormatPair> = render_sampleable.iter().copied().collect();
    dedup_formats(
        output_primary
            .iter()
            .copied()
            .filter(|p| allowed.contains(p)),
    )
}

fn secondary_scanout_formats(
    output_primary: &[DmabufFormatPair],
    default_feedback_fourccs: &[u32],
) -> Vec<DmabufFormatPair> {
    // Restrict FourCCs to R's default_feedback table so Smithay 0.7.1 never posts InvalidFormat,
    // while keeping D's native tiled modifiers for zero-copy Direct Scanout.
    let allowed_fourccs: HashSet<u32> = default_feedback_fourccs.iter().copied().collect();
    dedup_formats(
        output_primary
            .iter()
            .copied()
            .filter(|p| allowed_fourccs.contains(&p.fourcc)),
    )
}

#[must_use]
pub fn plan_surface_dmabuf_feedback(input: &SurfaceFeedbackInput<'_>) -> SurfaceDmabufFeedbackPlan {
    let fallback_formats = dedup_formats(input.render_sampleable_formats.iter().copied());
    let mut tranches = Vec::with_capacity(2);
    let mut use_reverse_copy_for_overlay = false;

    if can_advertise_scanout_tranche(input) {
        let is_secondary = input.output_device != input.render_device;
        let scanout_formats = if is_secondary {
            secondary_scanout_formats(
                input.output_primary_plane_formats,
                input.default_feedback_fourccs,
            )
        } else {
            primary_scanout_formats(
                input.output_primary_plane_formats,
                input.render_sampleable_formats,
            )
        };
        if !scanout_formats.is_empty() {
            tranches.push(FeedbackTranche {
                target_device: input.output_device,
                kind: FeedbackTrancheKind::Scanout,
                formats: scanout_formats,
            });
            use_reverse_copy_for_overlay =
                is_secondary && input.overlay_state == SurfaceOverlayState::TransientUnpromoted;
        }
    }

    if !fallback_formats.is_empty() {
        tranches.push(FeedbackTranche {
            target_device: input.render_device,
            kind: FeedbackTrancheKind::Fallback,
            formats: fallback_formats,
        });
    }

    SurfaceDmabufFeedbackPlan {
        main_device: input.render_device,
        tranches,
        use_reverse_copy_for_overlay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R_DEV: u64 = 0xE280;
    const D_DEV: u64 = 0xE281;
    const FOURCC_XR24: u32 = 0x3432_5258;
    const FOURCC_AR24: u32 = 0x3432_5241;
    const FOURCC_XB30: u32 = 0x3033_4258;
    const FOURCC_NV12: u32 = 0x3231_564E;
    const MOD_LINEAR: u64 = 0;
    const MOD_INTEL_X: u64 = 0x0100_0000_0000_0001;
    const MOD_NV_TILED: u64 = 0x0300_0000_0060_6014;

    fn render_sampleable() -> Vec<DmabufFormatPair> {
        vec![
            DmabufFormatPair::new(FOURCC_XR24, MOD_LINEAR),
            DmabufFormatPair::new(FOURCC_AR24, MOD_LINEAR),
            DmabufFormatPair::new(FOURCC_XR24, MOD_INTEL_X),
        ]
    }

    fn d_primary_plane() -> Vec<DmabufFormatPair> {
        vec![
            DmabufFormatPair::new(FOURCC_XR24, MOD_NV_TILED),
            DmabufFormatPair::new(FOURCC_XR24, MOD_LINEAR),
            DmabufFormatPair::new(FOURCC_XB30, MOD_NV_TILED),
            DmabufFormatPair::new(FOURCC_NV12, MOD_NV_TILED),
        ]
    }

    #[test]
    fn windowed_surface_targets_render_device_without_scanout_tranche() {
        let sampleable = render_sampleable();
        let d_plane = d_primary_plane();
        let plan = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: D_DEV,
            is_fullscreen: false,
            has_shader_override: false,
            has_active_capture_or_recording: false,
            capture_tap_supported: false,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_feedback_fourccs: &[FOURCC_XR24, FOURCC_AR24],
        });

        assert_eq!(plan.main_device, R_DEV);
        assert!(plan.scanout_tranche().is_none());
        let fallback = plan.fallback_tranche().expect("fallback tranche");
        assert_eq!(fallback.target_device, R_DEV);
        assert!(
            fallback
                .formats
                .contains(&DmabufFormatPair::new(FOURCC_XR24, MOD_LINEAR))
        );
        assert!(!plan.use_reverse_copy_for_overlay);
    }

    #[test]
    fn fullscreen_on_primary_intersects_primary_plane_and_sampleable() {
        let sampleable = render_sampleable();
        let r_plane = [
            DmabufFormatPair::new(FOURCC_XR24, MOD_INTEL_X),
            DmabufFormatPair::new(FOURCC_XB30, MOD_INTEL_X),
        ];
        let plan = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: R_DEV,
            is_fullscreen: true,
            has_shader_override: false,
            has_active_capture_or_recording: false,
            capture_tap_supported: false,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &r_plane,
            default_feedback_fourccs: &[FOURCC_XR24, FOURCC_AR24],
        });

        let scanout = plan.scanout_tranche().expect("scanout tranche");
        assert_eq!(scanout.target_device, R_DEV);
        assert_eq!(
            scanout.formats,
            vec![DmabufFormatPair::new(FOURCC_XR24, MOD_INTEL_X)]
        );
        assert_eq!(
            plan.fallback_tranche().expect("fallback").target_device,
            R_DEV
        );
        assert!(!plan.use_reverse_copy_for_overlay);
    }

    #[test]
    fn fullscreen_on_secondary_keeps_native_tiled_modifiers_and_restricts_fourccs_to_default() {
        let sampleable = render_sampleable();
        let d_plane = d_primary_plane();
        let plan = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: D_DEV,
            is_fullscreen: true,
            has_shader_override: false,
            has_active_capture_or_recording: false,
            capture_tap_supported: false,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_feedback_fourccs: &[FOURCC_XR24, FOURCC_AR24],
        });

        assert_eq!(plan.main_device, R_DEV);
        let scanout = plan.scanout_tranche().expect("secondary scanout tranche");
        assert_eq!(scanout.target_device, D_DEV);
        assert_eq!(
            scanout.formats,
            vec![
                DmabufFormatPair::new(FOURCC_XR24, MOD_NV_TILED),
                DmabufFormatPair::new(FOURCC_XR24, MOD_LINEAR),
            ]
        );
        assert!(
            !scanout
                .formats
                .iter()
                .any(|p| p.fourcc == FOURCC_XB30 || p.fourcc == FOURCC_NV12),
            "fourccs absent from R's default_feedback must be excluded"
        );
        let fallback = plan.fallback_tranche().expect("fallback tranche");
        assert_eq!(fallback.target_device, R_DEV);
        assert!(
            fallback
                .formats
                .contains(&DmabufFormatPair::new(FOURCC_XR24, MOD_LINEAR))
        );
        assert!(!plan.use_reverse_copy_for_overlay);
    }

    #[test]
    fn transient_osd_retains_secondary_tranche_with_reverse_copy_when_overlay_unavailable() {
        let sampleable = render_sampleable();
        let d_plane = d_primary_plane();
        let unpromoted = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: D_DEV,
            is_fullscreen: true,
            has_shader_override: false,
            has_active_capture_or_recording: false,
            capture_tap_supported: false,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::TransientUnpromoted,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_feedback_fourccs: &[FOURCC_XR24, FOURCC_AR24],
        });
        assert_eq!(
            unpromoted
                .scanout_tranche()
                .expect("retained")
                .target_device,
            D_DEV
        );
        assert!(unpromoted.use_reverse_copy_for_overlay);

        let promoted = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: D_DEV,
            is_fullscreen: true,
            has_shader_override: false,
            has_active_capture_or_recording: false,
            capture_tap_supported: false,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::PromotedToHardwarePlane,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_feedback_fourccs: &[FOURCC_XR24, FOURCC_AR24],
        });
        assert_eq!(
            promoted.scanout_tranche().expect("retained").target_device,
            D_DEV
        );
        assert!(!promoted.use_reverse_copy_for_overlay);
    }

    #[test]
    fn capture_recording_shader_override_transition_or_modal_revokes_secondary_tranche() {
        let sampleable = render_sampleable();
        let d_plane = d_primary_plane();
        let base = SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: D_DEV,
            is_fullscreen: true,
            has_shader_override: false,
            has_active_capture_or_recording: false,
            capture_tap_supported: false,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_feedback_fourccs: &[FOURCC_XR24],
        };

        let cases = [
            SurfaceFeedbackInput {
                has_active_capture_or_recording: true,
                ..base.clone()
            },
            SurfaceFeedbackInput {
                has_shader_override: true,
                ..base.clone()
            },
            SurfaceFeedbackInput {
                in_structural_transition: true,
                ..base.clone()
            },
            SurfaceFeedbackInput {
                overlay_state: SurfaceOverlayState::SustainedOpaqueModal,
                ..base.clone()
            },
            SurfaceFeedbackInput {
                is_fullscreen: false,
                ..base
            },
        ];

        for case in &cases {
            let plan = plan_surface_dmabuf_feedback(case);
            assert!(plan.scanout_tranche().is_none());
            assert!(!plan.use_reverse_copy_for_overlay);
            assert_eq!(
                plan.fallback_tranche().expect("fallback").target_device,
                R_DEV
            );
        }
    }

    #[test]
    fn active_capture_retains_scanout_tranche_when_capture_tap_supported() {
        let sampleable = render_sampleable();
        let d_plane = d_primary_plane();
        let base = SurfaceFeedbackInput {
            render_device: R_DEV,
            output_device: D_DEV,
            is_fullscreen: true,
            has_shader_override: false,
            has_active_capture_or_recording: true,
            capture_tap_supported: true,
            in_structural_transition: false,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_feedback_fourccs: &[FOURCC_XR24],
        };

        let retained = plan_surface_dmabuf_feedback(&base);
        assert_eq!(
            retained.scanout_tranche().expect("scanout").target_device,
            D_DEV
        );

        let revoked = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            capture_tap_supported: false,
            ..base.clone()
        });
        assert!(revoked.scanout_tranche().is_none());

        for blocked in [
            SurfaceFeedbackInput {
                has_shader_override: true,
                ..base.clone()
            },
            SurfaceFeedbackInput {
                in_structural_transition: true,
                ..base.clone()
            },
            SurfaceFeedbackInput {
                overlay_state: SurfaceOverlayState::SustainedOpaqueModal,
                ..base
            },
        ] {
            assert!(
                plan_surface_dmabuf_feedback(&blocked)
                    .scanout_tranche()
                    .is_none()
            );
        }
    }
}
