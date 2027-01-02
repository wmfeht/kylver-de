// SPDX-License-Identifier: MIT

use super::{SsdAction, SsdApp};
use kylver_core::WindowId;
use kylver_ssd::{
    BorderDashSpec, BorderPlacement, GlowPlacement, GlowPulseSpec, GradientKind, RenderMode,
    ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedGradientStop, ResolvedShadowLayer, compile_window_decoration,
};
use rune::Color;

fn custom_borders(conic: bool, dashed: bool) -> Vec<ResolvedBorderLayer> {
    let mut borders = Vec::new();
    if conic {
        borders.push(ResolvedBorderLayer {
            widths: [3.0; 4],
            placement: BorderPlacement::Outside,
            inset: 0.0,
            paint: ResolvedBorderPaint::Gradient {
                kind: GradientKind::Conic,
                angle_deg: 45.0,
                speed_deg_per_sec: 30.0,
                stops: vec![
                    ResolvedGradientStop {
                        pos: 0.0,
                        color: Color::WHITE,
                    },
                    ResolvedGradientStop {
                        pos: 0.5,
                        color: Color::BLACK,
                    },
                    ResolvedGradientStop {
                        pos: 1.0,
                        color: Color::WHITE,
                    },
                ],
            },
            dash: None,
            opacity: 1.0,
        });
    } else if dashed {
        borders.push(ResolvedBorderLayer {
            widths: [2.0; 4],
            placement: BorderPlacement::Outside,
            inset: 0.0,
            paint: ResolvedBorderPaint::Solid(Color::WHITE),
            dash: Some(BorderDashSpec {
                dash: 8.0,
                gap: 4.0,
                phase: 0.0,
                speed: 15.0,
            }),
            opacity: 1.0,
        });
    }
    borders
}

fn custom_glows(pulse_glow: bool) -> Vec<ResolvedGlowLayer> {
    if pulse_glow {
        vec![ResolvedGlowLayer {
            placement: GlowPlacement::Outer,
            x: 0.0,
            y: 0.0,
            blur: 12.0,
            spread: 0.0,
            color: Color::WHITE,
            opacity: 0.4,
            pulse: Some(GlowPulseSpec {
                min_opacity: 0.2,
                max_opacity: 0.8,
                period_secs: 2.0,
            }),
        }]
    } else {
        Vec::new()
    }
}

impl SsdApp {
    pub(super) fn check_custom(&mut self, action: SsdAction) {
        let SsdAction::SetCustomContinuous {
            win_id,
            conic,
            dashed,
            pulse_glow,
            punch_out,
            enabled,
        } = action
        else {
            unreachable!("expected continuous decoration")
        };
        let resolved = ResolvedDecoration {
            enabled,
            radii: [8.0; 4],
            continuous_corners: true,
            borders: custom_borders(conic, dashed),
            shadows: vec![ResolvedShadowLayer {
                x: 0.0,
                y: 4.0,
                blur: 16.0,
                spread: 2.0,
                color: Color::BLACK,
                opacity: 0.5,
                punch_out,
            }],
            glows: custom_glows(pulse_glow),
            transition_enabled: false,
            spring_stiffness: 420.0,
            spring_damping: 34.0,
        };
        let comp = compile_window_decoration(&resolved, 640, 480, 0.5, true);
        if let Err(e) = check_compiled_decoration(&comp, 640, 480) {
            self.invariant_err = Some(e);
        }
        let mut anim = kylver_ssd::DecorationAnimator::new();
        let _ = anim.set_target(WindowId(win_id), resolved.clone(), true);
        let transitioning = resolved.has_continuous_animation()
            && anim.is_window_transitioning(WindowId(win_id), true);
        if transitioning && !anim.is_animating() {
            self.invariant_err = Some((
                "animator-is-animating-matches-continuous".to_owned(),
                format!(
                    "set_target installed continuous decoration for win {win_id}: is_window_transitioning=true but is_animating=false"
                ),
            ));
        }
    }
}

pub(super) fn check_compiled_decoration(
    comp: &kylver_ssd::CompiledWindowDecoration,
    w: u32,
    h: u32,
) -> Result<(), (String, String)> {
    check_radii(comp.client_radii, (w, h))?;
    for pass in [comp.underlay.as_ref(), comp.overlay.as_ref()]
        .into_iter()
        .flatten()
    {
        check_slices(pass.mode)?;
        for inst in &pass.instances {
            check_instance(inst)?;
        }
    }
    Ok(())
}

fn check_radii(radii: [f32; 4], (w, h): (u32, u32)) -> Result<(), (String, String)> {
    let half_min = (w.min(h) as f32) * 0.5;
    for r in radii {
        let invalid = !r.is_finite() || r < 0.0;
        if invalid || exceeds_radius(r, (w, h), half_min) {
            return Err((
                "compiled-client-radii-bounds".to_owned(),
                format!("invalid client_radius {r} for {w}x{h}"),
            ));
        }
    }
    Ok(())
}

fn exceeds_radius(r: f32, (w, h): (u32, u32), half_min: f32) -> bool {
    w > 0 && h > 0 && r > half_min + 1e-3
}

fn check_slices(mode: RenderMode) -> Result<(), (String, String)> {
    let (tw, th) = mode.target_size();
    if tw == 0 || th == 0 {
        return Err((
            "compiled-target-nonzero".to_owned(),
            format!("compiled target size must be non-zero, got {tw}x{th}"),
        ));
    }
    Ok(())
}

fn check_instance(inst: &rune::render::Instance) -> Result<(), (String, String)> {
    if !inst.rect.iter().all(|v| v.is_finite()) {
        return Err((
            "compiled-instance-finite".to_owned(),
            format!("non-finite rect in compiled instance: {:?}", inst.rect),
        ));
    }
    Ok(())
}
