// SPDX-License-Identifier: MIT

use super::sanitized::verify_spec_sanitized;
use kylver_core::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderPlacement,
    BorderWidths, ColorRef, CornerRadiusSpec, DecorationSpec, DecorationTransitionSpec,
    GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind, GradientStopSpec, RadiusKind,
    ShadowLayerSpec,
};
use kylver_tokens::Rgba;

pub(super) fn check(
    bad: f32,
    angle_deg: f32,
    stop_count: usize,
    (min_op, max_op): (f32, f32),
) -> Result<(), (String, String)> {
    let stops: Vec<GradientStopSpec> = (0..stop_count)
        .map(|i| GradientStopSpec {
            pos: if i % 2 == 0 {
                1.0 - (i as f32 * 0.25)
            } else {
                bad
            },
            color: ColorRef::Token {
                name: " border.accent ".to_owned(),
                alpha: Some(bad),
                lighten: bad,
            },
        })
        .collect();
    let spec = DecorationSpec {
        enabled: true,
        radius: CornerRadiusSpec {
            kind: RadiusKind::Fixed([bad, 1000.0, -50.0, 12.0]),
            continuous: true,
            scale_with_roundness: true,
        },
        borders: extreme_borders(bad, angle_deg, &stops),
        shadows: extreme_shadows(bad),
        glows: (0..8)
            .map(|_| GlowLayerSpec {
                enabled: true,
                placement: GlowPlacement::Inner,
                x: -999.0,
                y: bad,
                blur: 999.0,
                spread: 999.0,
                color: ColorRef::token("surface.accent"),
                opacity: bad,
                pulse: Some(GlowPulseSpec {
                    period_secs: bad,
                    min_opacity: min_op,
                    max_opacity: max_op,
                }),
            })
            .collect(),
        transition: DecorationTransitionSpec {
            enabled: true,
            stiffness: Some(bad),
            damping: Some(bad),
        },
    };
    let sanitized = spec.sanitized();
    verify_spec_sanitized(&sanitized)
}

fn extreme_borders(bad: f32, angle_deg: f32, stops: &[GradientStopSpec]) -> Vec<BorderLayerSpec> {
    (0..8)
        .map(|_| BorderLayerSpec {
            enabled: true,
            widths: BorderWidths::Sides {
                top: bad,
                right: 999.0,
                bottom: -5.0,
                left: 2.0,
            },
            placement: BorderPlacement::Center,
            inset: bad,
            paint: BorderPaint::Gradient(BorderGradientSpec {
                kind: GradientKind::Conic,
                angle_deg,
                speed_deg_per_sec: bad,
                stops: stops.to_vec(),
            }),
            dash: Some(BorderDashSpec {
                dash: bad,
                gap: -10.0,
                phase: bad,
                speed: 9999.0,
            }),
            opacity: bad,
        })
        .collect()
}

fn extreme_shadows(bad: f32) -> Vec<ShadowLayerSpec> {
    (0..8)
        .map(|_| ShadowLayerSpec {
            enabled: true,
            x: bad,
            y: 999.0,
            blur: bad,
            spread: -999.0,
            color: ColorRef::Rgba(Rgba {
                r: bad,
                g: 2.0,
                b: -1.0,
                a: bad,
            }),
            opacity: bad,
            punch_out: true,
        })
        .collect()
}
