// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_tokens::{MotionOverride, SurfaceEffectsOverride, TransparencyOverride};
use rune::{El, Tx};

use crate::controls::{
    RowSpec, SliderFieldState, group_card, option_row, slider_field_el, switch_row,
};
use crate::state::SettingsState;

use super::{
    apply_backdrop_blur, apply_background_transparency, apply_glow_blur, apply_glow_spread,
    apply_menu_backdrop_dim, apply_raised_transparency, apply_shadow_blur, apply_shadow_offset_y,
    apply_shadow_spread, apply_unfocused_multiplier, apply_workspace_slide_gap,
};

const UNFOCUSED_SNAPS: &[f64] = &[1.0];
const ZERO_SNAP: &[f64] = &[0.0];

struct EffectSlider {
    key: &'static str,
    get: fn(&SettingsState) -> &SliderFieldState,
    get_mut: fn(&mut SettingsState) -> &mut SliderFieldState,
    snaps: &'static [f64],
    apply: fn(&mut SettingsState, f64, &mut Tx),
}

fn slider_row(state: &SettingsState, spec: RowSpec<'static>, field: EffectSlider) -> El {
    let slider = slider_field_el(
        state,
        &state.look,
        field.key,
        spec.title,
        field.get,
        field.get_mut,
        field.snaps,
        spec.disabled,
        field.apply,
    );
    option_row(&state.look, spec, slider)
}

pub(super) fn transparency_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let t = &state.theme_snapshot.tokens.transparency;
    let enabled = t.surface_opacity < 0.999 || t.raised_opacity < 0.999 || t.frosted_glass;

    opacity_rows(state, matches, &mut rows, enabled);
    glass_rows(state, matches, &mut rows, enabled);
    group_card(look, rows)
}

fn opacity_rows(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
    rows: &mut Vec<Option<El>>,
    enabled: bool,
) {
    let look = &state.look;
    if matches("transparency effects opacity translucent glass") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "transparency-enabled",
                "Transparency effects",
                "Enable translucent surfaces and compositor backdrop blur across panels and dialogs.",
            ),
            enabled,
            |s, on, _| s.set_transparency_enabled(on),
        )));
    }

    if matches("transparency background opacity surface percent") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "bg-transparency",
                "Background transparency",
                "Transparency percentage for primary window and panel surfaces (0% = fully opaque).",
            )
            .indented()
            .disabled(!enabled),
            EffectSlider {
                key: "appearance-bg-transparency",
                get: |s| &s.bg_transparency,
                get_mut: |s| &mut s.bg_transparency,
                snaps: &[],
                apply: apply_background_transparency,
            },
        )));
    }

    if matches("transparency raised surface opacity percent") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "raised-transparency",
                "Raised surface transparency",
                "Transparency percentage for navigation rails, grouped cards, and elevated chrome.",
            )
            .indented()
            .disabled(!enabled),
            EffectSlider {
                key: "appearance-raised-transparency",
                get: |s| &s.raised_transparency,
                get_mut: |s| &mut s.raised_transparency,
                snaps: &[],
                apply: apply_raised_transparency,
            },
        )));
    }
}

fn glass_rows(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
    rows: &mut Vec<Option<El>>,
    enabled: bool,
) {
    let look = &state.look;
    let t = &state.theme_snapshot.tokens.transparency;
    if matches("transparency frosted glass blur rim") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "frosted-glass",
                "Frosted glass",
                "Apply compositor Kawase backdrop blur and subtle rim highlight behind translucent chrome.",
            )
            .indented()
            .disabled(!enabled),
            t.frosted_glass,
            |s, on, _| {
                s.patch_transparency(TransparencyOverride {
                    frosted_glass: Some(on),
                    ..TransparencyOverride::default()
                });
            },
        )));
    }

    if matches("transparency backdrop blur radius pixels") {
        let blur_disabled = !enabled || !t.frosted_glass;
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "backdrop-blur",
                "Backdrop blur",
                "Frosted glass blur radius in logical pixels (0–64 px).",
            )
            .indented()
            .disabled(blur_disabled),
            EffectSlider {
                key: "appearance-backdrop-blur",
                get: |s| &s.backdrop_blur,
                get_mut: |s| &mut s.backdrop_blur,
                snaps: &[],
                apply: apply_backdrop_blur,
            },
        )));
    }

    if matches("transparency unfocused window multiplier dim") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "unfocused-multiplier",
                "Unfocused window multiplier",
                "Scale surface transparency while a window is inactive (1.00× = unchanged).",
            )
            .indented()
            .disabled(!enabled),
            EffectSlider {
                key: "appearance-unfocused-mult",
                get: |s| &s.unfocused_multiplier,
                get_mut: |s| &mut s.unfocused_multiplier,
                snaps: UNFOCUSED_SNAPS,
                apply: apply_unfocused_multiplier,
            },
        )));
    }
}

pub(super) fn effects_motion_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    glow_rows(state, matches, &mut rows);
    shadow_rows(state, matches, &mut rows);
    if matches("effects menu backdrop dimming scrim darken launcher") {
        rows.push(Some(menu_dimming(state)));
    }
    motion_rows(state, matches, &mut rows);
    group_card(look, rows)
}

fn effect_switch(
    look: &KylverLook,
    spec: RowSpec<'_>,
    checked: bool,
    patch: fn(bool) -> SurfaceEffectsOverride,
) -> El {
    switch_row(look, spec, checked, move |s, on, _| {
        s.patch_effects(patch(on))
    })
}

enum EffectSwitch {
    Glow,
    Shadow,
    BarGlow,
    BarShadow,
}

impl EffectSwitch {
    fn row(self, look: &KylverLook) -> El {
        let fx = &look.effects;
        match self {
            Self::Glow => effect_switch(
                look,
                RowSpec::new(
                    "element-glow",
                    "Element glow",
                    "Emit a subtle accent-tinted ambient glow behind floating panels and popovers.",
                ),
                fx.glow_on,
                |on| SurfaceEffectsOverride {
                    glow_enabled: Some(on),
                    ..SurfaceEffectsOverride::default()
                },
            ),
            Self::Shadow => effect_switch(
                look,
                RowSpec::new(
                    "drop-shadow",
                    "Drop shadow",
                    "Cast soft elevation shadows beneath floating menus, modals, and notification cards.",
                ),
                fx.shadow_on,
                |on| SurfaceEffectsOverride {
                    shadow_enabled: Some(on),
                    ..SurfaceEffectsOverride::default()
                },
            ),
            Self::BarGlow => effect_switch(
                look,
                RowSpec::new(
                    "bar-glow",
                    "Apply glow to bar",
                    "Extend accent glow to the docked or floating status bar.",
                )
                .indented()
                .disabled(!fx.glow_on),
                fx.bar_glow,
                |on| SurfaceEffectsOverride {
                    bar_glow: Some(on),
                    ..SurfaceEffectsOverride::default()
                },
            ),
            Self::BarShadow => effect_switch(
                look,
                RowSpec::new(
                    "bar-shadow",
                    "Apply shadow to bar",
                    "Cast a soft drop shadow beneath the status bar.",
                )
                .indented()
                .disabled(!fx.shadow_on),
                fx.bar_shadow,
                |on| SurfaceEffectsOverride {
                    bar_shadow: Some(on),
                    ..SurfaceEffectsOverride::default()
                },
            ),
        }
    }
}

fn glow_rows(state: &SettingsState, matches: &impl Fn(&str) -> bool, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let fx = &look.effects;
    if matches("effects element glow accent aura") {
        rows.push(Some(EffectSwitch::Glow.row(look)));
    }
    if matches("effects glow apply bar") {
        rows.push(Some(EffectSwitch::BarGlow.row(look)));
    }
    if matches("effects glow blur radius pixels") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "glow-blur",
                "Glow blur",
                "Blur radius of the ambient accent glow (0–48 px).",
            )
            .indented()
            .disabled(!fx.glow_on),
            EffectSlider {
                key: "appearance-glow-blur",
                get: |s| &s.glow_blur,
                get_mut: |s| &mut s.glow_blur,
                snaps: &[],
                apply: apply_glow_blur,
            },
        )));
    }

    if matches("effects glow spread pixels") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "glow-spread",
                "Glow spread",
                "Outward or inward glow expansion (-12 to 24 px).",
            )
            .indented()
            .disabled(!fx.glow_on),
            EffectSlider {
                key: "appearance-glow-spread",
                get: |s| &s.glow_spread,
                get_mut: |s| &mut s.glow_spread,
                snaps: ZERO_SNAP,
                apply: apply_glow_spread,
            },
        )));
    }
}

fn shadow_rows(state: &SettingsState, matches: &impl Fn(&str) -> bool, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let fx = &look.effects;
    if matches("effects drop shadow elevation") {
        rows.push(Some(EffectSwitch::Shadow.row(look)));
    }
    if matches("effects drop shadow apply bar") {
        rows.push(Some(EffectSwitch::BarShadow.row(look)));
    }
    if matches("effects drop shadow blur pixels") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "shadow-blur",
                "Shadow blur",
                "Softness radius of drop shadows (0–48 px).",
            )
            .indented()
            .disabled(!fx.shadow_on),
            EffectSlider {
                key: "appearance-shadow-blur",
                get: |s| &s.shadow_blur,
                get_mut: |s| &mut s.shadow_blur,
                snaps: &[],
                apply: apply_shadow_blur,
            },
        )));
    }

    if matches("effects drop shadow spread pixels") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "shadow-spread",
                "Shadow spread",
                "Shadow expansion or contraction (-12 to 24 px).",
            )
            .indented()
            .disabled(!fx.shadow_on),
            EffectSlider {
                key: "appearance-shadow-spread",
                get: |s| &s.shadow_spread,
                get_mut: |s| &mut s.shadow_spread,
                snaps: ZERO_SNAP,
                apply: apply_shadow_spread,
            },
        )));
    }

    if matches("effects drop shadow offset y vertical pixels") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "shadow-offset-y",
                "Shadow offset Y",
                "Vertical displacement of elevation shadows (-24 to 24 px).",
            )
            .indented()
            .disabled(!fx.shadow_on),
            EffectSlider {
                key: "appearance-shadow-offset-y",
                get: |s| &s.shadow_offset_y,
                get_mut: |s| &mut s.shadow_offset_y,
                snaps: ZERO_SNAP,
                apply: apply_shadow_offset_y,
            },
        )));
    }
}

fn menu_dimming(state: &SettingsState) -> El {
    slider_row(
        state,
        RowSpec::new(
            "menu-backdrop-dim",
            "Menu backdrop dimming",
            "Dimming scrim intensity behind the launcher overlay (0–100%).",
        ),
        EffectSlider {
            key: "appearance-menu-backdrop-dim",
            get: |s| &s.menu_backdrop_dim,
            get_mut: |s| &mut s.menu_backdrop_dim,
            snaps: &[],
            apply: apply_menu_backdrop_dim,
        },
    )
}

fn motion_rows(state: &SettingsState, matches: &impl Fn(&str) -> bool, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let motion = &state.theme_snapshot.tokens.motion;
    if matches("motion animations springs reduce motion transitions") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "animations",
                "Animations",
                "Enable spring-driven window poses, workspace slides, and UI control transitions.",
            ),
            motion.animations_enabled,
            |s, on, _| {
                s.patch_motion(MotionOverride {
                    animations_enabled: Some(on),
                    ..MotionOverride::default()
                });
            },
        )));
    }

    if matches("motion workspace slide gap pixels transition") {
        rows.push(Some(slider_row(
            state,
            RowSpec::new(
                "workspace-slide-gap",
                "Workspace slide gap",
                "Visual gap between adjacent workspaces during vertical slide transitions (0–128 px).",
            )
            .indented()
            .disabled(!motion.animations_enabled),
            EffectSlider {
                key: "appearance-workspace-slide-gap",
                get: |s| &s.workspace_slide_gap,
                get_mut: |s| &mut s.workspace_slide_gap,
                snaps: &[],
                apply: apply_workspace_slide_gap,
            },
        )));
    }
}
