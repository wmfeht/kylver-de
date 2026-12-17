// SPDX-License-Identifier: MIT

use super::{SsdAction, SsdApp};
use kylver_core::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderWidths, ColorRef,
    DecorationSpec, GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind, GradientStopSpec,
    ShadowLayerSpec, WindowId,
};
use kylver_kit::KylverLook;
use kylver_ssd::{RenderMode, compile_window_decoration, resolve_spec};

fn custom_borders(conic: bool, dashed: bool) -> Vec<BorderLayerSpec> {
    let mut borders = Vec::new();
    if conic {
        borders.push(BorderLayerSpec {
            widths: BorderWidths::Uniform(3.0),
            paint: BorderPaint::Gradient(BorderGradientSpec {
                kind: GradientKind::Conic,
                angle_deg: 45.0,
                speed_deg_per_sec: 30.0,
                stops: vec![
                    GradientStopSpec {
                        pos: 0.0,
                        color: ColorRef::token("border.accent"),
                    },
                    GradientStopSpec {
                        pos: 0.5,
                        color: ColorRef::token("border.danger"),
                    },
                    GradientStopSpec {
                        pos: 1.0,
                        color: ColorRef::token("border.accent"),
                    },
                ],
            }),
            ..BorderLayerSpec::default()
        });
    } else if dashed {
        borders.push(BorderLayerSpec {
            widths: BorderWidths::Uniform(2.0),
            dash: Some(BorderDashSpec {
                dash: 8.0,
                gap: 4.0,
                phase: 0.0,
                speed: 15.0,
            }),
            ..BorderLayerSpec::default()
        });
    }
    borders
}

fn custom_glows(pulse_glow: bool) -> Vec<GlowLayerSpec> {
    if pulse_glow {
        vec![GlowLayerSpec {
            enabled: true,
            placement: GlowPlacement::Outer,
            blur: 12.0,
            opacity: 0.4,
            pulse: Some(GlowPulseSpec {
                min_opacity: 0.2,
                max_opacity: 0.8,
                period_secs: 2.0,
            }),
            ..GlowLayerSpec::default()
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
        let borders = custom_borders(conic, dashed);
        let shadows = vec![ShadowLayerSpec {
            enabled: true,
            x: 0.0,
            y: 4.0,
            blur: 16.0,
            spread: 2.0,
            opacity: 0.5,
            punch_out,
            ..ShadowLayerSpec::default()
        }];
        let glows = custom_glows(pulse_glow);
        let spec = DecorationSpec {
            enabled,
            borders,
            shadows,
            glows,
            ..DecorationSpec::default()
        };
        let look = KylverLook::from_tokens(&self.tokens);
        let resolved = resolve_spec(&spec, &self.tokens, &look);
        // Also directly test compile_window_decoration on custom resolved spec.
        let comp = compile_window_decoration(&resolved, 640, 480, 0.5, true);
        if let Err(e) = check_compiled_decoration(&comp, 640, 480) {
            self.invariant_err = Some(e);
        }
        // Test DecorationAnimator directly with custom continuous decoration!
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
    if let RenderMode::NineSlice {
        patch_width,
        patch_height,
        slice_left,
        slice_top,
        slice_right,
        slice_bottom,
        ..
    } = mode
        && (slice_left + slice_right > patch_width || slice_top + slice_bottom > patch_height)
    {
        return Err((
            "nine-slice-bounds".to_owned(),
            format!(
                "slices ({slice_left}+{slice_right}, {slice_top}+{slice_bottom}) exceed patch ({patch_width}, {patch_height})"
            ),
        ));
    }
    Ok(())
}

fn check_instance(inst: &rune::render::Instance) -> Result<(), (String, String)> {
    for f in inst
        .rect
        .iter()
        .chain(inst.radii.iter())
        .chain(inst.fill.iter())
        .chain(inst.border.iter())
    {
        if !f.is_finite() {
            return Err((
                "compiled-instance-finite".to_owned(),
                format!("non-finite float {f} in compiled instance"),
            ));
        }
    }
    Ok(())
}
