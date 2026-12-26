// SPDX-License-Identifier: MIT

//! Kylver visual look bundle (`KylverLook`) mapping [`kylver_tokens::SemanticTokens`] onto
//! `rune_kit::Kit`, linear-light [`rune::Color`] tokens, font [`Families`], [`Transparency`], and
//! [`SurfaceEffects`].

use kylver_tokens::{SemanticTokens, SurfaceEffectsTokens, TransparencyTokens, clamp_roundness};
use rune::{Color, El, Shadow, TextStyle};
use rune_kit::{Kit, Radius};

use crate::clamp_unit;
use crate::icons::{self, IconName};

mod palette;

#[inline]
const fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// Base corner radius scale at `100%` roundness (`roundness == 1.0`).
pub const BASE_RADIUS: Radius = Radius {
    xs: 3.0,
    sm: 5.0,
    md: 6.0,
    lg: 9.0,
    xl: 14.0,
};

/// Minimum overlay opacity floor when frosted glass blur is enabled (`0.0` honors user opacity
/// down to fully transparent while keeping foreground text and icons opaque).
pub const OVERLAY_ALPHA_FLOOR_FROSTED: f32 = 0.0;

/// Minimum overlay opacity floor when transparency is active without frosted blur (`0.0` honors
/// user opacity down to fully transparent while keeping foreground text and icons opaque).
pub const OVERLAY_ALPHA_FLOOR_PLAIN: f32 = 0.0;

/// Primary proportional UI (`sans`) and monospace (`mono`) font family names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Families {
    /// Proportional UI sans-serif family or CSS family list.
    pub sans: String,
    /// Monospace family or CSS family list for badges, code, and numeric readouts.
    pub mono: String,
}

impl Default for Families {
    fn default() -> Self {
        let tokens = SemanticTokens::dark_default();
        Self {
            sans: tokens.typography.sans,
            mono: tokens.typography.mono,
        }
    }
}

impl Families {
    /// Creates a new `(sans, mono)` font family pair.
    #[must_use]
    pub fn new(sans: impl Into<String>, mono: impl Into<String>) -> Self {
        Self {
            sans: sans.into(),
            mono: mono.into(),
        }
    }
}

/// Spacing ramp in logical points derived from [`kylver_tokens::SpaceTokens`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    /// Micro spacing (`2.0`).
    pub xxs: f32,
    /// Extra-small spacing (`space.xs`).
    pub xs: f32,
    /// Small spacing (`space.sm`).
    pub sm: f32,
    /// Medium spacing (`space.md`).
    pub md: f32,
    /// Large spacing (`space.lg`).
    pub lg: f32,
    /// Extra-large spacing (`space.xl`).
    pub xl: f32,
    /// Double extra-large spacing (`space.xl * 1.5`).
    pub xxl: f32,
    /// Default horizontal top-bar height (`space.bar_height`).
    pub bar_height: f32,
}

/// Extra typographic styles layered on top of `rune_kit::Kit::ty`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ramp {
    /// Panel and dialog titles.
    pub title: TextStyle,
    /// Uppercase section headings and group dividers.
    pub heading: TextStyle,
}

/// Derived surface fills for cards, selected rows, tiles, and modal backdrops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fills {
    /// Muted interactive control backdrop (unselected switches, segmented rails, neutral buttons).
    pub muted: Color,
    /// Subtle accent selection wash.
    pub highlight: Color,
    /// Modal backdrop scrim behind floating panels and menus.
    pub panel_scrim: Color,
    /// Pinned-grid / card tile fill.
    pub tile: Color,
    /// Soft tinted group header fill.
    pub folder_header: Color,
}

/// Resolved surface transparency and frosted-glass parameters derived from
/// [`kylver_tokens::TransparencyTokens`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transparency {
    /// `true` when surface transparency or frosted glass is active (`surface_opacity < 1.0`,
    /// `raised_opacity < 1.0`, or `frosted_glass == true`).
    pub enabled: bool,
    /// Effective opacity (`0.0..=1.0`) for primary shell surfaces.
    pub surface_opacity: f32,
    /// Effective opacity (`0.0..=1.0`) for raised chrome and cards.
    pub raised_opacity: f32,
    /// Effective opacity (`0.0..=1.0`) for floating overlays, tracking the active surface/raised
    /// transparency tokens cleanly.
    pub overlay_opacity: f32,
    /// `true` when frosted-glass backdrop blur and rim highlight are active.
    pub frosted_glass: bool,
    /// Backdrop blur sigma in logical pixels (`0.0` when `!frosted_glass`).
    pub backdrop_blur: f32,
    /// Subtle frosted rim highlight color (`Color::TRANSPARENT` when `!frosted_glass`).
    pub frost_border: Color,
}

impl Default for Transparency {
    fn default() -> Self {
        Self::disabled()
    }
}

impl Transparency {
    /// Completely opaque surfaces with frosted glass disabled.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            surface_opacity: 1.0,
            raised_opacity: 1.0,
            overlay_opacity: 1.0,
            frosted_glass: false,
            backdrop_blur: 0.0,
            frost_border: Color::TRANSPARENT,
        }
    }

    /// Resolves transparency parameters from [`TransparencyTokens`], theme polarity (`is_light`),
    /// and window focus state (`focused`).
    #[must_use]
    pub fn from_tokens(tokens: &TransparencyTokens, is_light: bool, focused: bool) -> Self {
        let norm = tokens.normalized();
        if norm.enabled == Some(false) {
            return Self::disabled();
        }
        let focus_mult = if focused {
            1.0
        } else {
            norm.unfocused_multiplier
        };

        let bg_trans = ((1.0 - norm.surface_opacity) * focus_mult).clamp(0.0, 1.0);
        let raised_trans = ((1.0 - norm.raised_opacity) * focus_mult).clamp(0.0, 1.0);
        let surface_opacity = (1.0 - bg_trans).clamp(0.0, 1.0);
        let raised_opacity = (1.0 - raised_trans).clamp(0.0, 1.0);

        let enabled = surface_opacity < 0.999 || raised_opacity < 0.999 || norm.frosted_glass;
        if !enabled {
            return Self::disabled();
        }

        let floor = if norm.frosted_glass {
            OVERLAY_ALPHA_FLOOR_FROSTED
        } else {
            OVERLAY_ALPHA_FLOOR_PLAIN
        };
        let overlay_opacity = surface_opacity
            .min(raised_opacity)
            .max(floor)
            .clamp(0.0, 1.0);
        let (backdrop_blur, frost_border) = if norm.frosted_glass {
            let rim = Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: if is_light { 0.45 } else { 0.16 },
            };
            (norm.backdrop_blur, rim)
        } else {
            (0.0, Color::TRANSPARENT)
        };

        Self {
            enabled: true,
            surface_opacity,
            raised_opacity,
            overlay_opacity,
            frosted_glass: norm.frosted_glass,
            backdrop_blur,
            frost_border,
        }
    }

    /// Lifts `border` slightly in OKLab lightness and ensures its alpha meets the frosted rim
    /// minimum when [`Self::frosted_glass`] is enabled.
    #[must_use]
    pub fn frosted_border(self, border: Color) -> Color {
        let base_a = clamp_unit(border.a, 1.0);
        if !self.frosted_glass {
            return Color {
                a: base_a,
                ..border
            };
        }
        let [l, a, b, _] = border.to_oklab();
        let lifted_l = if l.is_finite() {
            (l + 0.06).clamp(0.0, 1.0)
        } else {
            0.06
        };
        let safe_a = finite_or(a, 0.0);
        let safe_b = finite_or(b, 0.0);
        let rim_a = clamp_unit(self.frost_border.a, 0.0);
        Color::from_oklab([lifted_l, safe_a, safe_b, base_a.max(rim_a)])
    }

    /// Returns the panel surface fill for `base`, applying [`Self::overlay_opacity`] when
    /// transparency is enabled or keeping a fully opaque (`a = 1.0`) surface fill when disabled.
    #[must_use]
    pub fn panel_fill(self, base: Color) -> Color {
        if !self.enabled {
            return Color { a: 1.0, ..base };
        }
        let base_a = clamp_unit(base.a, 1.0);
        let factor = clamp_unit(self.overlay_opacity, 1.0);
        Color {
            a: clamp_unit(base_a * factor, 1.0),
            ..base
        }
    }

    /// Replaces `color`'s alpha with [`Self::overlay_opacity`] when transparency is active.
    #[must_use]
    pub const fn overlay_color(self, color: Color) -> Color {
        if self.enabled {
            Color {
                a: clamp_unit(self.overlay_opacity, 1.0),
                ..color
            }
        } else {
            Color {
                a: clamp_unit(color.a, 1.0),
                ..color
            }
        }
    }

    /// Forces `color` to full opacity (`a = 1.0`) when transparency is active (e.g. for slider
    /// knobs and solid contrast pills).
    #[must_use]
    pub const fn opaque(self, color: Color) -> Color {
        if self.enabled {
            Color { a: 1.0, ..color }
        } else {
            Color {
                a: clamp_unit(color.a, 1.0),
                ..color
            }
        }
    }

    /// Applies [`El::backdrop_blur`] to `el` when frosted glass and a finite positive blur radius
    /// are configured.
    #[must_use]
    pub fn apply_backdrop(self, el: El) -> El {
        if self.frosted_glass && finite_non_neg(self.backdrop_blur) > 0.0 {
            el.backdrop_blur(self.backdrop_blur)
        } else {
            el
        }
    }
}

/// Resolved drop-shadow, accent-glow, and panel border effects applied to floating shell surfaces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceEffects {
    /// Enables the ambient accent glow shadow.
    pub glow_on: bool,
    /// Accent glow color (full opacity; multiplied by [`Self::glow_opacity`]).
    pub glow_color: Color,
    /// Accent glow opacity in `[0.0, 1.0]`.
    pub glow_opacity: f32,
    /// Accent glow blur radius in logical pixels.
    pub glow_blur: f32,
    /// Accent glow spread radius in logical pixels.
    pub glow_spread: f32,
    /// Accent glow horizontal offset in logical pixels.
    pub glow_offset_x: f32,
    /// Accent glow vertical offset in logical pixels.
    pub glow_offset_y: f32,
    /// Whether status bars also inherit [`Self::glow_on`].
    pub bar_glow: bool,
    /// Enables the dark elevation drop shadow.
    pub shadow_on: bool,
    /// Drop shadow color (full opacity; multiplied by [`Self::shadow_opacity`]).
    pub shadow_color: Color,
    /// Drop shadow opacity in `[0.0, 1.0]`.
    pub shadow_opacity: f32,
    /// Drop shadow blur radius in logical pixels.
    pub shadow_blur: f32,
    /// Drop shadow spread radius in logical pixels.
    pub shadow_spread: f32,
    /// Drop shadow horizontal offset in logical pixels.
    pub shadow_offset_x: f32,
    /// Drop shadow vertical offset in logical pixels.
    pub shadow_offset_y: f32,
    /// Whether status bars also inherit [`Self::shadow_on`].
    pub bar_shadow: bool,
    /// Whether status bars render an inner-edge structural border.
    pub bar_border: bool,
    /// Whether floating panels render a structural border.
    pub panel_border: bool,
    /// Optional explicit override color for floating panel borders.
    pub panel_border_color: Option<Color>,
    /// Optional explicit override width for floating panel borders.
    pub panel_border_width: Option<f32>,
    /// Whether status bars inherit drop shadow and glow effects from the active window decoration
    /// pack (#63).
    pub bar_decoration_effects: bool,
    /// Whether shell panels, popups, modals, HUDs, notification toasts, Start Menu, and floating
    /// status bars inherit borders, glow, and drop shadow styling from the active window
    /// decoration pack (#92).
    pub shell_inherit_decorations: bool,
}

/// Resolved border paint for a shell chrome surface inheriting window decorations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShellBorderPaint {
    /// Single solid linear color (with border opacity already applied).
    Solid(Color),
    /// Two-stop vertical gradient (top edge to bottom edge) mapped onto `El::border_gradient`.
    Gradient {
        /// Top edge border color.
        top: Color,
        /// Bottom edge border color.
        bottom: Color,
    },
}

/// Optional dashed stroke parameters for an inherited shell chrome border.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellBorderDash {
    /// Dash length along the perimeter in logical pixels.
    pub dash: f32,
    /// Gap length along the perimeter in logical pixels.
    pub gap: f32,
    /// Initial phase offset along the perimeter in logical pixels.
    pub phase: f32,
}

/// Resolved primary border ring inherited from the active window decoration pack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellBorderSpec {
    /// Per-side `[top, right, bottom, left]` widths in logical pixels.
    pub widths: [f32; 4],
    /// Solid or vertical-gradient border paint.
    pub paint: ShellBorderPaint,
    /// Optional dashed stroke parameters.
    pub dash: Option<ShellBorderDash>,
}

impl ShellBorderSpec {
    /// Returns the widest positive finite edge stroke width.
    #[must_use]
    pub fn max_width(&self) -> f32 {
        self.widths
            .into_iter()
            .map(finite_non_neg)
            .fold(0.0_f32, f32::max)
    }

    /// Returns `true` when all four sides share the same border width.
    #[must_use]
    pub fn is_uniform(&self) -> bool {
        let w = finite_non_neg(self.widths[0]);
        (finite_non_neg(self.widths[1]) - w).abs() < 1e-3
            && (finite_non_neg(self.widths[2]) - w).abs() < 1e-3
            && (finite_non_neg(self.widths[3]) - w).abs() < 1e-3
    }

    /// Applies this resolved border ring onto `el`, preserving solid/gradient paint, per-side
    /// widths, and optional dash pattern.
    #[must_use]
    pub fn apply_to(&self, mut el: El) -> El {
        let max_w = self.max_width();
        if max_w <= 0.0 {
            return el;
        }
        el = match self.paint {
            ShellBorderPaint::Solid(color) if self.is_uniform() => el.border(max_w, color),
            ShellBorderPaint::Solid(color) => {
                el.border_sides(self.widths.map(finite_non_neg), color)
            }
            ShellBorderPaint::Gradient { top, bottom } => el.border_gradient(max_w, top, bottom),
        };
        match self.dash {
            Some(dash) => dash.apply_to(el),
            None => el,
        }
    }
}

impl ShellBorderDash {
    fn apply_to(self, el: El) -> El {
        let dash = finite_non_neg(self.dash);
        let gap = finite_non_neg(self.gap);
        if dash > 0.0 && gap > 0.0 {
            el.border_dash(dash, gap)
                .border_dash_phase(finite_or(self.phase, 0.0))
        } else {
            el
        }
    }
}

/// Resolved drop-shadow or glow layer mapped onto [`rune::Shadow`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellShadowSpec {
    /// Horizontal offset in logical pixels.
    pub x: f32,
    /// Vertical offset in logical pixels.
    pub y: f32,
    /// Gaussian blur radius in logical pixels.
    pub blur: f32,
    /// Spread expansion/contraction in logical pixels.
    pub spread: f32,
    /// Linear color with effective opacity already applied to `color.a`.
    pub color: Color,
    /// `false` for outer drop shadows / outer halo glows; `true` for inner rim glows.
    pub inset: bool,
}

impl ShellShadowSpec {
    /// Converts this resolved layer into a sanitized [`rune::Shadow`].
    #[must_use]
    pub fn to_rune_shadow(self) -> Shadow {
        Shadow {
            x: finite_or(self.x, 0.0),
            y: finite_or(self.y, 0.0),
            blur: finite_non_neg(self.blur),
            spread: finite_or(self.spread, 0.0),
            color: Color {
                a: clamp_unit(self.color.a, 0.0),
                ..self.color
            },
            inset: self.inset,
        }
    }

    /// Computes outward bleed distance in logical pixels (`0.0` for inner/inset or invisible layers).
    #[must_use]
    pub fn outward_bleed_px(self) -> f32 {
        if self.inset || clamp_unit(self.color.a, 0.0) <= 1e-4 {
            return 0.0;
        }
        shadow_extent(self.blur, self.spread, self.x, self.y).max(0.0)
    }
}

fn shadow_extent(blur: f32, spread: f32, x: f32, y: f32) -> f32 {
    let ox = finite_or(x, 0.0).abs();
    let oy = finite_or(y, 0.0).abs();
    finite_non_neg(blur) * 1.5 + finite_non_neg(spread) + ox.max(oy)
}

/// Resolved window-decoration chrome spec attached to [`KylverLook`] for shell surfaces
/// inheriting active window decoration packs (`decorations/*/decoration.luau`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellDecorationChrome {
    /// Active window decoration pack ID (e.g. `"kylver.default"`, `"kylver.neon"`,
    /// `"kylver.minimal"`).
    pub pack_id: String,
    /// Resolved corner radius in logical pixels (already scaled by theme roundness), if any.
    pub corner_radius: Option<f32>,
    /// Primary resolved border ring, if the active pack defines an enabled border.
    pub border: Option<ShellBorderSpec>,
    /// Resolved outer drop-shadow layers from the active decoration pack.
    pub shadows: Vec<ShellShadowSpec>,
    /// Resolved outer halo (`inset = false`) and inner rim (`inset = true`) glow layers.
    pub glows: Vec<ShellShadowSpec>,
    /// `true` when reduced motion (`animations_enabled == false`) settled dynamic glow pulses.
    pub reduced_motion: bool,
}

impl ShellDecorationChrome {
    /// Returns `true` when at least one visible shadow or glow layer is active.
    #[must_use]
    pub fn has_visible_effects(&self) -> bool {
        self.shadows
            .iter()
            .chain(self.glows.iter())
            .any(|layer| clamp_unit(layer.color.a, 0.0) > 1e-4)
    }

    /// Computes the maximum outward bleed distance (in logical pixels, clamped to `0.0..=64.0`)
    /// needed so outer shadows and outer glows render unclipped inside a surface.
    #[must_use]
    pub fn max_bleed_px(&self) -> f32 {
        let mut max_ext = 0.0_f32;
        for layer in self.shadows.iter().chain(self.glows.iter()) {
            max_ext = max_ext.max(layer.outward_bleed_px());
        }
        max_ext.ceil().clamp(0.0, 64.0)
    }

    /// Applies all visible drop-shadow and outer/inner glow layers onto `el`.
    #[must_use]
    pub fn apply_effects_to(&self, mut el: El) -> El {
        for layer in self.shadows.iter().chain(self.glows.iter()) {
            if clamp_unit(layer.color.a, 0.0) > 1e-4 {
                el = el.box_shadow(layer.to_rune_shadow());
            }
        }
        el
    }
}

impl SurfaceEffects {
    /// Default accent glow opacity on dark themes.
    pub const DEFAULT_GLOW_OPACITY: f32 = 0.20;

    /// Builds [`SurfaceEffects`] from [`SurfaceEffectsTokens`], accent color, and theme polarity.
    #[must_use]
    pub fn from_tokens(tokens: &SurfaceEffectsTokens, accent: Color, is_light: bool) -> Self {
        let norm = tokens.normalized();
        let glow_on = norm
            .glow_enabled
            .unwrap_or(!is_light && norm.glow_blur > 0.0);
        let shadow_on = norm.shadow_enabled.unwrap_or(norm.shadow_blur > 0.0);
        Self {
            glow_on,
            glow_color: accent,
            glow_opacity: if is_light {
                0.12
            } else {
                Self::DEFAULT_GLOW_OPACITY
            },
            glow_blur: norm.glow_blur,
            glow_spread: norm.glow_spread,
            glow_offset_x: 0.0,
            glow_offset_y: 0.0,
            bar_glow: norm.bar_glow,
            shadow_on,
            shadow_color: Color::BLACK,
            shadow_opacity: if is_light { 0.22 } else { 0.45 },
            shadow_blur: norm.shadow_blur,
            shadow_spread: norm.shadow_spread,
            shadow_offset_x: 0.0,
            shadow_offset_y: norm.shadow_offset_y,
            bar_shadow: norm.bar_shadow,
            bar_border: norm.bar_border,
            panel_border: norm.panel_border,
            panel_border_color: None,
            panel_border_width: None,
            bar_decoration_effects: norm.bar_decoration_effects,
            shell_inherit_decorations: norm.shell_inherit_decorations,
        }
    }

    /// Attaches an explicit border color and width override when [`Self::panel_border`] is enabled.
    #[must_use]
    pub const fn with_panel_border(mut self, color: Option<Color>, width: Option<f32>) -> Self {
        if self.panel_border {
            self.panel_border_color = color;
            self.panel_border_width = width;
        } else {
            self.panel_border_color = None;
            self.panel_border_width = None;
        }
        self
    }

    /// Returns a copy gated for docked status bars (`bar_glow` and `bar_shadow`).
    #[must_use]
    pub const fn for_bar(&self) -> Self {
        Self {
            glow_on: self.glow_on && self.bar_glow,
            shadow_on: self.shadow_on && self.bar_shadow,
            ..*self
        }
    }

    /// Computes the maximum outward bleed distance (in logical pixels, clamped to `0.0..=64.0`)
    /// needed so active glow and drop-shadow effects render unclipped inside a surface.
    #[must_use]
    pub fn max_bleed_px(&self) -> f32 {
        if !self.glow_on && !self.shadow_on {
            return 0.0;
        }

        let mut max_ext = 0.0_f32;
        if self.glow_on {
            max_ext = max_ext.max(shadow_extent(
                self.glow_blur,
                self.glow_spread,
                self.glow_offset_x,
                self.glow_offset_y,
            ));
        }
        if self.shadow_on {
            max_ext = max_ext.max(shadow_extent(
                self.shadow_blur,
                self.shadow_spread,
                self.shadow_offset_x,
                self.shadow_offset_y,
            ));
        }
        max_ext.ceil().clamp(0.0, 64.0)
    }

    /// Applies configured drop shadow and accent glow box-shadows onto `el`, sanitizing any
    /// non-finite offsets, blur, spread, or opacity values.
    #[must_use]
    pub fn apply_to(&self, mut el: El) -> El {
        if self.shadow_on {
            el = el.box_shadow(Shadow {
                x: finite_or(self.shadow_offset_x, 0.0),
                y: finite_or(self.shadow_offset_y, 0.0),
                blur: finite_non_neg(self.shadow_blur),
                spread: finite_or(self.shadow_spread, 0.0),
                color: self
                    .shadow_color
                    .alpha(clamp_unit(self.shadow_opacity, 0.0)),
                inset: false,
            });
        }
        if self.glow_on {
            el = el.box_shadow(Shadow {
                x: finite_or(self.glow_offset_x, 0.0),
                y: finite_or(self.glow_offset_y, 0.0),
                blur: finite_non_neg(self.glow_blur),
                spread: finite_or(self.glow_spread, 0.0),
                color: self.glow_color.alpha(clamp_unit(self.glow_opacity, 0.0)),
                inset: false,
            });
        }
        el
    }
}

/// Complete Kylver visual token bundle derived directly from [`SemanticTokens`].
#[derive(Clone, Debug)]
pub struct KylverLook {
    /// Active theme name/slug (e.g. `"kylver-dark"`).
    pub name: String,
    /// `true` when authored for light surfaces.
    pub is_light: bool,
    /// Fully populated [`rune_kit::Kit`] for Rune Kit controls, menus, and popovers.
    pub kit: Kit,
    /// Compositor canvas / root backdrop (`surface.base`).
    pub bg_base: Color,
    /// Slightly lifted chrome container (`surface.raised`).
    pub bg_raised: Color,
    /// Top bar & docked chrome surface (`surface.bar`).
    pub bg_bar: Color,
    /// Elevated pill / card surface (`surface.elevated`).
    pub bg_elevated: Color,
    /// Floating popover, menu, or overlay surface (`surface.overlay`).
    pub bg_overlay: Color,
    /// Translucent backdrop dim behind modals (`surface.scrim`).
    pub bg_scrim: Color,
    /// Primary brand/focus accent fill (`surface.accent`).
    pub accent: Color,
    /// Subtle structural hairline (`border.subtle`).
    pub border_subtle: Color,
    /// Standard structural border (`border.base`).
    pub border_base: Color,
    /// Focused/active accent border (`border.accent`).
    pub border_accent: Color,
    /// Destructive/error border (`border.danger`).
    pub border_danger: Color,
    /// High-contrast primary ink (`text.strong`).
    pub text_strong: Color,
    /// Standard body ink (`text.base`).
    pub text_base: Color,
    /// Secondary muted ink (`text.muted`).
    pub text_muted: Color,
    /// Accent foreground ink (`text.accent`).
    pub text_accent: Color,
    /// Error/destructive ink (`text.danger`).
    pub text_danger: Color,
    /// Warning status ink (`text.warning`).
    pub text_warning: Color,
    /// Success status ink (`text.success`).
    pub text_success: Color,
    /// Resolved UI sans-serif and monospace font families.
    pub families: Families,
    /// Base UI font size in logical pixels (`typography.base_size`).
    pub base_font_size: f32,
    /// Base chrome corner radius before roundness scaling.
    pub base_radius: f32,
    /// Clamped parametric roundness multiplier in `[0.0, 2.0]`.
    pub roundness: f32,
    /// Master toggle for spring and transition animations.
    pub animations: bool,
    /// Spacing ramp in logical pixels.
    pub space: Space,
    /// Extra title/heading typography ramp.
    pub ty: Ramp,
    /// Derived control & overlay fills.
    pub fill: Fills,
    /// Drop-shadow and accent-glow surface effects.
    pub effects: SurfaceEffects,
    /// Surface opacity and frosted-glass parameters.
    pub transparency: Transparency,
    /// Expanded scrollbar width on pointer hover (`Some(8.0)` by default).
    pub scrollbar_hover_width: Option<f32>,
    /// Optional resolved window decoration chrome inherited from the active decoration pack.
    pub decoration: Option<ShellDecorationChrome>,
}

impl Default for KylverLook {
    fn default() -> Self {
        Self::from_tokens(&SemanticTokens::default())
    }
}

impl KylverLook {
    /// Derives a complete [`KylverLook`] from [`SemanticTokens`] assuming an active/focused surface.
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        Self::from_tokens_with_focus(tokens, true)
    }

    /// Scales a base corner radius by [`Self::roundness`] (`0–200%`), clamping negative or
    /// non-finite values to `0.0`.
    #[must_use]
    pub fn round(&self, base: f32) -> f32 {
        scale_radius(base, self.roundness)
    }

    /// Computes a concentric inner corner radius: `max(0.0, self.round(outer_base) - padding)`.
    #[must_use]
    pub fn concentric_round(&self, outer_base: f32, padding: f32) -> f32 {
        let pad = if padding.is_finite() {
            padding.max(0.0)
        } else {
            0.0
        };
        (self.round(outer_base) - pad).max(0.0)
    }

    /// Returns the typography scale factor relative to the canonical `12.0pt` base size.
    #[must_use]
    pub fn font_scale(&self) -> f32 {
        if self.base_font_size.is_finite() && self.base_font_size > 0.0 {
            (self.base_font_size / 12.0).clamp(0.5, 2.5)
        } else {
            1.0
        }
    }

    /// Returns `(sans, mono)` font family strings for Rune's font stack configuration.
    #[must_use]
    pub fn font_families(&self) -> (&str, &str) {
        (self.families.sans.as_str(), self.families.mono.as_str())
    }

    /// Sets the expanded scrollbar width on pointer hover (`6.0..=24.0` logical px), or `None`
    /// when hover expansion is disabled. Non-finite or non-positive values normalize to `None`.
    #[must_use]
    pub fn with_scrollbar_hover_width(mut self, width: Option<f32>) -> Self {
        self.scrollbar_hover_width = width
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w.clamp(6.0, 24.0));
        self
    }

    /// Attaches resolved window-decoration chrome from the active window decoration pack.
    #[must_use]
    pub fn with_decoration(mut self, decoration: Option<ShellDecorationChrome>) -> Self {
        self.decoration = decoration;
        self
    }

    /// Returns the inherited [`ShellDecorationChrome`] for shell panels, popups, modals, HUDs,
    /// notification toasts, and Start Menu when `effects.shell_inherit_decorations` is enabled.
    #[must_use]
    pub fn active_panel_decoration(&self) -> Option<&ShellDecorationChrome> {
        if self.effects.shell_inherit_decorations {
            self.decoration.as_ref()
        } else {
            None
        }
    }

    /// Returns the inherited [`ShellDecorationChrome`] driving drop shadow and glow effects on
    /// the status bar.
    ///
    /// - Docked bar (`floating == false`): active only when `effects.bar_decoration_effects` is
    ///   enabled (#63).
    /// - Floating bar (`floating == true`): active when either `effects.bar_decoration_effects`
    ///   (#63) or `effects.shell_inherit_decorations` (#92) is enabled.
    #[must_use]
    pub fn active_bar_decoration_effects(&self, floating: bool) -> Option<&ShellDecorationChrome> {
        if self.effects.bar_decoration_effects {
            self.decoration.as_ref()
        } else {
            self.active_bar_decoration_border(floating)
        }
    }

    /// Returns the inherited [`ShellDecorationChrome`] driving full 4-sided window borders and
    /// corner radius on the status bar.
    ///
    /// Strictly gated to `floating == true` so docked bars remain flush against the screen edge
    /// without 4-sided window borders (#92).
    #[must_use]
    pub fn active_bar_decoration_border(&self, floating: bool) -> Option<&ShellDecorationChrome> {
        if floating && self.effects.shell_inherit_decorations {
            self.decoration.as_ref()
        } else {
            None
        }
    }

    /// Computes the effective outward shadow/glow bleed (in logical pixels) required for a status
    /// bar surface. Returns `0.0` whenever `transparent == true` (`BarBackgroundMode::Transparent`
    /// hides bar chrome and effects).
    #[must_use]
    pub fn bar_shadow_bleed_px(&self, floating: bool, transparent: bool) -> f32 {
        if transparent {
            return 0.0;
        }
        if let Some(dec) = self.active_bar_decoration_effects(floating) {
            dec.max_bleed_px()
        } else {
            self.effects.for_bar().max_bleed_px()
        }
    }

    /// Applies either inherited decoration drop shadows/glows (when
    /// `effects.shell_inherit_decorations` is enabled) or theme [`SurfaceEffects`] to a floating
    /// shell panel element.
    #[must_use]
    pub fn apply_panel_effects(&self, el: El) -> El {
        if let Some(dec) = self.active_panel_decoration() {
            dec.apply_effects_to(el)
        } else {
            self.effects.apply_to(el)
        }
    }

    /// Resolves a shell panel's effective corner radius, preferring the active window decoration
    /// pack's resolved radius when `effects.shell_inherit_decorations` is enabled (preserving
    /// square corners when `default_radius <= 0.0` or theme `roundness <= 0.0`).
    #[must_use]
    pub fn panel_corner_radius(&self, default_radius: f32) -> f32 {
        let fallback = finite_non_neg(default_radius);
        if fallback <= 0.0 || self.roundness <= 0.0 {
            return 0.0;
        }
        if let Some(dec) = self.active_panel_decoration()
            && let Some(r) = dec.corner_radius
        {
            return finite_non_neg(r);
        }
        fallback
    }

    /// Renders a semantic Lucide [`IconName`] with optical stroke-weight scaling.
    #[must_use]
    pub fn icon_el(&self, name: IconName, size: f32, color: Color) -> El {
        icons::icon_el(name, size, color)
    }
}

fn scale_radius(base: f32, factor: f32) -> f32 {
    if !base.is_finite() || base <= 0.0 {
        return 0.0;
    }
    let f = clamp_roundness(factor);
    ((base * f) * 100.0).round() / 100.0
}

fn scale_radii(base: Radius, factor: f32) -> Radius {
    Radius {
        xs: scale_radius(base.xs, factor),
        sm: scale_radius(base.sm, factor),
        md: scale_radius(base.md, factor),
        lg: scale_radius(base.lg, factor),
        xl: scale_radius(base.xl, factor),
    }
}

#[cfg(test)]
mod tests;
