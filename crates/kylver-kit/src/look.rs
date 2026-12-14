//! Kylver visual look bundle (`KylverLook`) mapping [`kylver_tokens::SemanticTokens`] onto
//! `rune_kit::Kit`, linear-light [`rune::Color`] tokens, font [`Families`], [`Transparency`], and
//! [`SurfaceEffects`].

use kylver_tokens::{SemanticTokens, SurfaceEffectsTokens, TransparencyTokens, clamp_roundness};
use rune::{Color, El, Shadow, TextStyle};
use rune_kit::{Kit, PaletteFocus, PaletteSeed, Radius, StateColors};

use crate::clamp_unit;
use crate::icons::{self, IconName};
use crate::to_rune_color;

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
        if self.frosted_glass && self.backdrop_blur.is_finite() && self.backdrop_blur > 0.0 {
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
            ShellBorderPaint::Solid(color) => {
                if self.is_uniform() {
                    el.border(max_w, color)
                } else {
                    el.border_sides(self.widths.map(finite_non_neg), color)
                }
            }
            ShellBorderPaint::Gradient { top, bottom } => el.border_gradient(max_w, top, bottom),
        };
        if let Some(dash) = self.dash {
            let d = finite_non_neg(dash.dash);
            let g = finite_non_neg(dash.gap);
            if d > 0.0 && g > 0.0 {
                el = el
                    .border_dash(d, g)
                    .border_dash_phase(finite_or(dash.phase, 0.0));
            }
        }
        el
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
        let b = finite_non_neg(self.blur);
        let s = finite_non_neg(self.spread);
        let ox = finite_or(self.x, 0.0).abs();
        let oy = finite_or(self.y, 0.0).abs();
        (b * 1.5 + s + ox.max(oy)).max(0.0)
    }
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
        let extent = |blur: f32, spread: f32, offset_x: f32, offset_y: f32| -> f32 {
            let b = if blur.is_finite() { blur.max(0.0) } else { 0.0 };
            let s = if spread.is_finite() {
                spread.max(0.0)
            } else {
                0.0
            };
            let ox = if offset_x.is_finite() {
                offset_x.abs()
            } else {
                0.0
            };
            let oy = if offset_y.is_finite() {
                offset_y.abs()
            } else {
                0.0
            };
            b * 1.5 + s + ox.max(oy)
        };

        let mut max_ext = 0.0_f32;
        if self.glow_on {
            max_ext = max_ext.max(extent(
                self.glow_blur,
                self.glow_spread,
                self.glow_offset_x,
                self.glow_offset_y,
            ));
        }
        if self.shadow_on {
            max_ext = max_ext.max(extent(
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

    /// Derives a complete [`KylverLook`] from [`SemanticTokens`] and explicit window focus state.
    #[must_use]
    pub fn from_tokens_with_focus(tokens: &SemanticTokens, focused: bool) -> Self {
        let norm = tokens.clone().normalized();
        let roundness = clamp_roundness(norm.roundness);

        let bg_base = to_rune_color(norm.surface.base);
        let bg_raised = to_rune_color(norm.surface.raised);
        let bg_bar = to_rune_color(norm.surface.bar);
        let bg_elevated = to_rune_color(norm.surface.elevated);
        let bg_overlay = to_rune_color(norm.surface.overlay);
        let bg_scrim = to_rune_color(norm.surface.scrim);
        let accent = to_rune_color(norm.surface.accent);

        let border_subtle = to_rune_color(norm.border.subtle);
        let border_base = to_rune_color(norm.border.base);
        let border_accent = to_rune_color(norm.border.accent);
        let border_danger = to_rune_color(norm.border.danger);

        let text_strong = to_rune_color(norm.text.strong);
        let text_base = to_rune_color(norm.text.base);
        let text_muted = to_rune_color(norm.text.muted);
        let text_accent = to_rune_color(norm.text.accent);
        let text_danger = to_rune_color(norm.text.danger);
        let text_warning = to_rune_color(norm.text.warning);
        let text_success = to_rune_color(norm.text.success);

        let mut kit = map_kit(
            &norm,
            bg_base,
            bg_raised,
            bg_elevated,
            bg_scrim,
            accent,
            border_subtle,
            border_base,
            border_accent,
            border_danger,
            text_strong,
            text_base,
            text_muted,
            text_accent,
            text_danger,
            text_warning,
            text_success,
        );
        kit.radius = scale_radii(BASE_RADIUS, roundness);

        let transparency = Transparency::from_tokens(&norm.transparency, norm.is_light, focused);
        if transparency.enabled {
            apply_transparency(&mut kit, transparency);
        }

        // Canonical unscaled base ramp matching `kit.ty` so callers scaling via
        // `PanelStyle::font_scale` (or `look.font_scale()`) scale each style exactly once.
        let ty = Ramp {
            title: TextStyle {
                size: 14.0,
                weight: 600.0,
                ..kit.ty.ui
            }
            .lh(20.0),
            heading: TextStyle {
                size: 11.0,
                weight: 600.0,
                tracking: 1.2,
                ..kit.ty.small_medium
            }
            .lh(16.0),
        };

        let space = Space {
            xxs: (norm.space.xs * 0.5).max(1.0),
            xs: norm.space.xs,
            sm: norm.space.sm,
            md: norm.space.md,
            lg: norm.space.lg,
            xl: norm.space.xl,
            xxl: norm.space.xl * 1.5,
            bar_height: norm.space.bar_height,
        };

        let tile_alpha = if transparency.enabled {
            (0.72 * transparency.overlay_opacity).clamp(0.0, 1.0)
        } else {
            0.72
        };
        let fill = Fills {
            muted: bg_elevated,
            highlight: kit.alpha(accent, 0.18),
            panel_scrim: bg_scrim,
            tile: kit.alpha(bg_elevated, tile_alpha),
            folder_header: kit.alpha(accent, 0.11),
        };

        let effects = SurfaceEffects::from_tokens(&norm.effects, accent, norm.is_light);
        let families = Families::new(norm.typography.sans, norm.typography.mono);

        Self {
            name: norm.name,
            is_light: norm.is_light,
            kit,
            bg_base,
            bg_raised,
            bg_bar,
            bg_elevated,
            bg_overlay,
            bg_scrim,
            accent,
            border_subtle,
            border_base,
            border_accent,
            border_danger,
            text_strong,
            text_base,
            text_muted,
            text_accent,
            text_danger,
            text_warning,
            text_success,
            families,
            base_font_size: norm.typography.base_size,
            base_radius: norm.base_radius,
            roundness,
            animations: norm.motion.animations_enabled,
            space,
            ty,
            fill,
            effects,
            transparency,
            scrollbar_hover_width: Some(8.0),
            decoration: None,
        }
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
        if self.effects.bar_decoration_effects
            || (floating && self.effects.shell_inherit_decorations)
        {
            self.decoration.as_ref()
        } else {
            None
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

#[expect(
    clippy::too_many_arguments,
    reason = "maps pre-converted linear SemanticTokens channels onto rune_kit::Palette"
)]
fn map_kit(
    tokens: &SemanticTokens,
    bg_base: Color,
    bg_raised: Color,
    bg_elevated: Color,
    bg_scrim: Color,
    accent: Color,
    border_subtle: Color,
    border_base: Color,
    border_accent: Color,
    border_danger: Color,
    text_strong: Color,
    text_base: Color,
    text_muted: Color,
    text_accent: Color,
    text_danger: Color,
    text_warning: Color,
    text_success: Color,
) -> Kit {
    let mut kit = Kit::from_palette_focus(
        PaletteSeed {
            bg: bg_base,
            fg: text_base,
            accent,
        },
        PaletteFocus::Accent,
    );
    let raised = Kit::from_palette(PaletteSeed {
        bg: bg_raised,
        fg: text_base,
        accent,
    })
    .c;

    let a = |c: Color, alpha: f32| kit.alpha(c, clamp_unit(c.a, 1.0) * clamp_unit(alpha, 1.0));
    let mut p = kit.c;

    p.page = bg_base;
    p.bg_base = bg_base;
    p.bg_deep = bg_raised;
    p.layer_01 = bg_raised;
    p.layer_02 = bg_elevated;
    p.layer_03 = raised.layer_02;
    p.layer_04 = raised.layer_03;
    p.surface_raised = bg_raised;
    p.surface_raised_base = bg_raised;
    p.surface_weak = bg_raised;

    p.bg_button_neutral = bg_elevated;
    p.surface_base = bg_elevated;
    p.surface_disabled = a(bg_elevated, 0.35);
    p.scrim = bg_scrim;

    p.bg_accent = accent;
    p.text_accent = text_accent;
    p.icon_accent = text_accent;
    p.border_active = border_accent;
    p.border_focus = border_accent;
    p.hover = a(accent, 0.14);
    p.surface_hover = p.hover;
    p.surface_raised_hover = p.hover;
    p.pressed = a(accent, 0.22);

    p.border_muted = border_subtle;
    p.border_base = border_base;
    p.border_strong = border_base;
    p.border_weak = border_base;
    p.border_disabled = a(border_subtle, 0.45);
    p.border_hover = a(border_accent, 0.68);
    p.std_border = border_base;

    p.text_strong = text_strong;
    p.text_base = text_base;
    p.std_text = text_base;
    p.icon_base = text_base;
    p.std_icon_strong = text_strong;

    p.text_muted = text_muted;
    p.text_weak = text_muted;
    p.text_faint = a(text_muted, 0.72);
    p.icon_muted = text_muted;
    p.icon_faint = a(text_muted, 0.72);
    p.icon_weaker = a(text_muted, 0.58);
    p.std_icon = text_muted;

    let inverse = contrasting_ink(accent, bg_base, text_strong);
    for c in [
        &mut p.text_inverse,
        &mut p.text_contrast,
        &mut p.text_invert_strong,
        &mut p.icon_inverse,
        &mut p.icon_contrast,
        &mut p.std_icon_invert,
        &mut p.submit_fg,
        &mut p.submit_icon,
    ] {
        *c = inverse;
    }

    p.danger = StateColors {
        bg: a(text_danger, 0.14),
        fg: text_danger,
        border: a(border_danger, 0.48),
        icon: text_danger,
    };
    p.warning = StateColors {
        bg: a(text_warning, 0.14),
        fg: text_warning,
        border: a(text_warning, 0.42),
        icon: text_warning,
    };
    p.success = StateColors {
        bg: a(text_success, 0.14),
        fg: text_success,
        border: a(text_success, 0.42),
        icon: text_success,
    };
    p.info = StateColors {
        bg: a(accent, 0.12),
        fg: text_accent,
        border: a(border_accent, 0.42),
        icon: text_accent,
    };

    kit.dark = !tokens.is_light;
    kit.c = p;
    kit
}

fn contrasting_ink(surface: Color, candidate_a: Color, candidate_b: Color) -> Color {
    let contrast = |x: Color, y: Color| {
        let lx = x.luminance();
        let ly = y.luminance();
        let (hi, lo) = if lx >= ly { (lx, ly) } else { (ly, lx) };
        (hi + 0.05) / (lo + 0.05)
    };
    let best_theme = if contrast(surface, candidate_a) >= contrast(surface, candidate_b) {
        candidate_a
    } else {
        candidate_b
    };
    if contrast(surface, best_theme) >= 4.5 {
        return best_theme;
    }
    if contrast(surface, Color::BLACK) >= contrast(surface, Color::WHITE) {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

fn scale_alpha(color: Color, factor: f32) -> Color {
    Color {
        a: clamp_unit(clamp_unit(color.a, 1.0) * clamp_unit(factor, 1.0), 1.0),
        ..color
    }
}

fn apply_transparency(kit: &mut Kit, transparency: Transparency) {
    let p = &mut kit.c;
    p.page = scale_alpha(p.page, transparency.surface_opacity);
    p.bg_base = scale_alpha(p.bg_base, transparency.surface_opacity);

    p.bg_deep = scale_alpha(p.bg_deep, transparency.raised_opacity);
    p.surface_raised = scale_alpha(p.surface_raised, transparency.raised_opacity);
    p.surface_raised_base = scale_alpha(p.surface_raised_base, transparency.raised_opacity);
    p.surface_weak = scale_alpha(p.surface_weak, transparency.raised_opacity);
    p.layer_01 = scale_alpha(p.layer_01, transparency.raised_opacity);
    p.layer_02 = scale_alpha(p.layer_02, transparency.raised_opacity);
    p.layer_03 = scale_alpha(p.layer_03, transparency.raised_opacity);
    p.layer_04 = scale_alpha(p.layer_04, transparency.raised_opacity);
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
mod tests {
    use kylver_tokens::{bundled_presets, kylver_light, tokyo_night};
    use rune::el;

    use super::*;

    #[test]
    fn from_tokens_maps_palette_kit_families_and_roundness() {
        let mut tokens = tokyo_night();
        tokens.roundness = 1.5;
        tokens.typography.sans = "IBM Plex Sans".to_owned();
        tokens.typography.mono = "FiraCode Nerd Font".to_owned();
        tokens.typography.base_size = 15.0;

        let look = KylverLook::from_tokens(&tokens);
        assert_eq!(look.name, "tokyo-night");
        assert!(!look.is_light);
        assert!(look.kit.dark);
        assert_eq!(look.bg_base, to_rune_color(tokens.surface.base));
        assert_eq!(look.bg_raised, to_rune_color(tokens.surface.raised));
        assert_eq!(look.bg_bar, to_rune_color(tokens.surface.bar));
        assert_eq!(look.bg_elevated, to_rune_color(tokens.surface.elevated));
        assert_eq!(look.bg_overlay, to_rune_color(tokens.surface.overlay));
        assert_eq!(look.bg_scrim, to_rune_color(tokens.surface.scrim));
        assert_eq!(look.accent, to_rune_color(tokens.surface.accent));
        assert_eq!(look.border_subtle, to_rune_color(tokens.border.subtle));
        assert_eq!(look.border_base, to_rune_color(tokens.border.base));
        assert_eq!(look.border_accent, to_rune_color(tokens.border.accent));
        assert_eq!(look.border_danger, to_rune_color(tokens.border.danger));
        assert_eq!(look.text_strong, to_rune_color(tokens.text.strong));
        assert_eq!(look.text_base, to_rune_color(tokens.text.base));
        assert_eq!(look.text_muted, to_rune_color(tokens.text.muted));
        assert_eq!(look.text_accent, to_rune_color(tokens.text.accent));
        assert_eq!(look.text_danger, to_rune_color(tokens.text.danger));
        assert_eq!(look.text_warning, to_rune_color(tokens.text.warning));
        assert_eq!(look.text_success, to_rune_color(tokens.text.success));

        assert_eq!(look.families.sans, "IBM Plex Sans");
        assert_eq!(look.families.mono, "FiraCode Nerd Font");
        assert_eq!(
            look.font_families(),
            ("IBM Plex Sans", "FiraCode Nerd Font")
        );
        assert!((look.font_scale() - 1.25).abs() < 1e-6);

        // Parametric roundness and concentric math
        assert!((look.round(8.0) - 12.0).abs() < 1e-4);
        assert!((look.concentric_round(8.0, 4.0) - 8.0).abs() < 1e-4);
        assert_eq!(look.concentric_round(4.0, 20.0), 0.0);
        assert_eq!(look.round(-5.0), 0.0);
        assert_eq!(look.round(f32::NAN), 0.0);
        assert!((look.kit.radius.md - 9.0).abs() < 1e-4);
    }

    #[test]
    fn from_tokens_supports_all_bundled_presets_and_light_polarity() {
        for preset in bundled_presets() {
            let look = KylverLook::from_tokens(&preset);
            assert_eq!(look.is_light, preset.is_light);
            assert_eq!(look.kit.dark, !preset.is_light);
            assert_eq!(look.kit.c.bg_accent, to_rune_color(preset.surface.accent));
            assert_eq!(look.kit.c.danger.fg, to_rune_color(preset.text.danger));
            assert_eq!(look.kit.c.warning.fg, to_rune_color(preset.text.warning));
            assert_eq!(look.kit.c.success.fg, to_rune_color(preset.text.success));
        }

        let light = KylverLook::from_tokens(&kylver_light());
        assert!(light.is_light);
        assert!(!light.kit.dark);
        assert!(!light.effects.glow_on);
        assert!(light.effects.shadow_on);
    }

    #[test]
    fn transparency_and_surface_effects_helpers_behave_consistently() {
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.surface_opacity = 0.80;
        tokens.transparency.raised_opacity = 0.85;
        tokens.transparency.frosted_glass = true;
        tokens.transparency.backdrop_blur = 20.0;
        tokens.transparency.unfocused_multiplier = 1.5;

        let focused = KylverLook::from_tokens_with_focus(&tokens, true);
        assert!(focused.transparency.enabled);
        assert!(focused.transparency.frosted_glass);
        assert!((focused.transparency.surface_opacity - 0.80).abs() < 1e-4);
        assert!((focused.transparency.raised_opacity - 0.85).abs() < 1e-4);
        assert!((focused.transparency.overlay_opacity - 0.80).abs() < 1e-4);

        let unfocused = KylverLook::from_tokens_with_focus(&tokens, false);
        // 20% * 1.5 = 30% transparency -> 0.70 alpha
        assert!((unfocused.transparency.surface_opacity - 0.70).abs() < 1e-4);

        let frosted = focused.transparency.frosted_border(focused.border_subtle);
        assert!(frosted.to_oklab()[0] >= focused.border_subtle.to_oklab()[0]);
        assert!(frosted.a >= focused.transparency.frost_border.a);

        let fill = focused.transparency.panel_fill(focused.bg_base);
        assert!((fill.a - focused.transparency.overlay_opacity).abs() < 1e-4);

        // SurfaceEffects bleed and apply_to smoke test
        assert!(focused.effects.glow_on);
        assert!(focused.effects.shadow_on);
        assert!(focused.effects.max_bleed_px() > 0.0);
        let bar_fx = focused.effects.for_bar();
        assert!(!bar_fx.glow_on);
        assert!(!bar_fx.shadow_on);
        assert_eq!(bar_fx.max_bleed_px(), 0.0);
        let _panel = focused.effects.apply_to(el().size(320.0, 200.0));
    }

    #[test]
    fn transparency_and_effects_sanitize_non_finite_and_out_of_range_inputs() {
        let mut t = Transparency {
            enabled: true,
            surface_opacity: f32::NAN,
            raised_opacity: f32::INFINITY,
            overlay_opacity: f32::NAN,
            frosted_glass: true,
            backdrop_blur: f32::INFINITY,
            frost_border: Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 5.0,
            },
        };

        let border = t.frosted_border(Color {
            r: 0.2,
            g: 0.3,
            b: 0.4,
            a: f32::NAN,
        });
        assert!(border.a.is_finite() && (0.0..=1.0).contains(&border.a));

        let fill = t.panel_fill(Color {
            r: 0.1,
            g: 0.1,
            b: 0.1,
            a: f32::INFINITY,
        });
        assert!(fill.a.is_finite() && (0.0..=1.0).contains(&fill.a));

        let ov = t.overlay_color(Color::WHITE);
        assert!(ov.a.is_finite() && (0.0..=1.0).contains(&ov.a));

        t.overlay_opacity = -2.0;
        assert_eq!(t.overlay_color(Color::WHITE).a, 0.0);
        t.overlay_opacity = 4.0;
        assert_eq!(t.overlay_color(Color::WHITE).a, 1.0);

        // Non-finite backdrop blur does not panic or emit invalid blur.
        let _card = t.apply_backdrop(el().size(100.0, 100.0));
        t.backdrop_blur = f32::NAN;
        let _card2 = t.apply_backdrop(el().size(100.0, 100.0));

        let mut fx = KylverLook::default().effects;
        fx.shadow_blur = f32::NAN;
        fx.shadow_spread = f32::INFINITY;
        fx.shadow_offset_x = f32::NEG_INFINITY;
        fx.shadow_offset_y = f32::NAN;
        fx.shadow_opacity = f32::NAN;
        fx.glow_blur = -10.0;
        fx.glow_spread = f32::NAN;
        fx.glow_offset_x = f32::INFINITY;
        fx.glow_offset_y = f32::NEG_INFINITY;
        fx.glow_opacity = 3.0;
        let _sanitized = fx.apply_to(el().size(200.0, 120.0));
    }

    #[test]
    fn surface_effects_from_tokens_honors_explicit_toggle_and_border_flags() {
        let accent = Color::WHITE;

        // Default derived behavior (`None`) preserves dark glow and disables light glow.
        let mut tokens = SurfaceEffectsTokens::dark_default();
        let derived_dark = SurfaceEffects::from_tokens(&tokens, accent, false);
        assert!(derived_dark.glow_on);
        assert!(derived_dark.shadow_on);
        assert!(!derived_dark.bar_glow);
        assert!(!derived_dark.bar_shadow);
        assert!(derived_dark.panel_border);
        assert!(derived_dark.bar_border);

        let derived_light = SurfaceEffects::from_tokens(&tokens, accent, true);
        assert!(!derived_light.glow_on);
        assert!(derived_light.shadow_on);

        // Explicit `glow_enabled: Some(false)` disables glow without erasing `glow_blur`.
        tokens.glow_enabled = Some(false);
        tokens.shadow_enabled = Some(false);
        let disabled = SurfaceEffects::from_tokens(&tokens, accent, false);
        assert!(!disabled.glow_on);
        assert_eq!(disabled.glow_blur, 18.0);
        assert!(!disabled.shadow_on);
        assert_eq!(disabled.shadow_blur, 20.0);

        // Explicit `glow_enabled: Some(true)` enables glow even on light themes, and bar/border
        // flags propagate cleanly.
        tokens.glow_enabled = Some(true);
        tokens.shadow_enabled = Some(true);
        tokens.bar_glow = true;
        tokens.bar_shadow = true;
        tokens.panel_border = false;
        tokens.bar_border = false;
        let explicit_light = SurfaceEffects::from_tokens(&tokens, accent, true);
        assert!(explicit_light.glow_on);
        assert!(explicit_light.shadow_on);
        assert!(explicit_light.bar_glow);
        assert!(explicit_light.bar_shadow);
        assert!(!explicit_light.panel_border);
        assert!(!explicit_light.bar_border);

        let bar_fx = explicit_light.for_bar();
        assert!(bar_fx.glow_on);
        assert!(bar_fx.shadow_on);
    }

    #[test]
    fn kylver_look_with_scrollbar_hover_width_sanitizes_and_clamps() {
        let base = KylverLook::default();
        assert_eq!(base.scrollbar_hover_width, Some(8.0));

        assert_eq!(
            base.clone()
                .with_scrollbar_hover_width(Some(12.0))
                .scrollbar_hover_width,
            Some(12.0)
        );
        assert_eq!(
            base.clone()
                .with_scrollbar_hover_width(Some(2.0))
                .scrollbar_hover_width,
            Some(6.0)
        );
        assert_eq!(
            base.clone()
                .with_scrollbar_hover_width(Some(40.0))
                .scrollbar_hover_width,
            Some(24.0)
        );
        assert_eq!(
            base.clone()
                .with_scrollbar_hover_width(None)
                .scrollbar_hover_width,
            None
        );
        for invalid in [0.0, -4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                base.clone()
                    .with_scrollbar_hover_width(Some(invalid))
                    .scrollbar_hover_width,
                None,
                "invalid width {invalid} must normalize to None"
            );
        }
    }

    #[test]
    fn transparency_honors_disabled_and_low_medium_high_opacity_without_high_floors() {
        // 1. Disabled transparency produces fully opaque panel fills and zero blur.
        let mut disabled_tokens = SemanticTokens::dark_default();
        disabled_tokens.transparency.surface_opacity = 1.0;
        disabled_tokens.transparency.raised_opacity = 1.0;
        disabled_tokens.transparency.frosted_glass = false;
        disabled_tokens.transparency.backdrop_blur = 24.0;
        let disabled = KylverLook::from_tokens(&disabled_tokens);
        assert!(!disabled.transparency.enabled);
        assert!(!disabled.transparency.frosted_glass);
        assert_eq!(disabled.transparency.backdrop_blur, 0.0);
        assert!((disabled.transparency.overlay_opacity - 1.0).abs() < 1e-6);
        // Even though `surface.overlay` carries alpha < 1.0, disabled transparency forces 1.0.
        assert!((disabled.transparency.panel_fill(disabled.bg_overlay).a - 1.0).abs() < 1e-6);

        // 2. Low, medium, and high opacities propagate faithfully with frosted blur on AND off.
        for frosted in [false, true] {
            for level in [0.20_f32, 0.55_f32, 0.90_f32] {
                let mut tokens = SemanticTokens::dark_default();
                tokens.transparency.surface_opacity = level;
                tokens.transparency.raised_opacity = 0.96;
                tokens.transparency.frosted_glass = frosted;
                tokens.transparency.backdrop_blur = 18.0;

                let look = KylverLook::from_tokens(&tokens);
                assert!(look.transparency.enabled);
                assert_eq!(look.transparency.frosted_glass, frosted);
                assert!(
                    (look.transparency.overlay_opacity - level).abs() < 1e-4,
                    "frosted={frosted} level={level}: expected overlay_opacity={level}, got {}",
                    look.transparency.overlay_opacity
                );
                let expected_blur = if frosted { 18.0 } else { 0.0 };
                assert!((look.transparency.backdrop_blur - expected_blur).abs() < 1e-4);

                let expected_panel_a = look.bg_overlay.a * level;
                assert!(
                    (look.transparency.panel_fill(look.bg_overlay).a - expected_panel_a).abs()
                        < 1e-4
                );
                assert!(
                    (look.fill.tile.a - (0.72 * level)).abs() < 1e-4,
                    "tile fill alpha must track overlay_opacity"
                );
            }
        }

        // 3. Lowering raised_opacity alone also lowers overlay_opacity cleanly.
        let mut raised_only = SemanticTokens::dark_default();
        raised_only.transparency.surface_opacity = 0.95;
        raised_only.transparency.raised_opacity = 0.35;
        raised_only.transparency.frosted_glass = false;
        let raised_look = KylverLook::from_tokens(&raised_only);
        assert!((raised_look.transparency.overlay_opacity - 0.35).abs() < 1e-4);
    }

    #[test]
    fn shell_decoration_chrome_gating_separates_docked_bar_floating_bar_and_panels() {
        let chrome = ShellDecorationChrome {
            pack_id: "kylver.neon".to_owned(),
            corner_radius: Some(10.0),
            border: Some(ShellBorderSpec {
                widths: [2.5; 4],
                paint: ShellBorderPaint::Gradient {
                    top: Color::WHITE,
                    bottom: Color::BLACK,
                },
                dash: None,
            }),
            shadows: vec![ShellShadowSpec {
                x: 0.0,
                y: 10.0,
                blur: 24.0,
                spread: 0.0,
                color: Color::BLACK.alpha(0.45),
                inset: false,
            }],
            glows: vec![
                ShellShadowSpec {
                    x: 0.0,
                    y: 0.0,
                    blur: 24.0,
                    spread: 2.0,
                    color: Color::WHITE.alpha(0.34),
                    inset: false,
                },
                ShellShadowSpec {
                    x: 0.0,
                    y: 0.0,
                    blur: 6.0,
                    spread: 0.0,
                    color: Color::WHITE.alpha(0.20),
                    inset: true,
                },
            ],
            reduced_motion: false,
        };
        assert_eq!(chrome.max_bleed_px(), 46.0);
        assert!(chrome.has_visible_effects());

        // Default flags (both false): neither panels nor bars inherit decoration chrome.
        let base_tokens = SemanticTokens::dark_default();
        let look_off = KylverLook::from_tokens(&base_tokens).with_decoration(Some(chrome.clone()));
        assert!(look_off.active_panel_decoration().is_none());
        assert!(look_off.active_bar_decoration_effects(false).is_none());
        assert!(look_off.active_bar_decoration_effects(true).is_none());
        assert!(look_off.active_bar_decoration_border(false).is_none());
        assert!(look_off.active_bar_decoration_border(true).is_none());
        assert_eq!(look_off.bar_shadow_bleed_px(false, false), 0.0);
        assert_eq!(look_off.bar_shadow_bleed_px(true, false), 0.0);

        // #63 only (`bar_decoration_effects = true`): docked & floating bars get shadow/glow bleed,
        // neither gets 4-sided window borders, panels stay on default styling.
        let mut bar_only_tokens = SemanticTokens::dark_default();
        bar_only_tokens.effects.bar_decoration_effects = true;
        let look_bar =
            KylverLook::from_tokens(&bar_only_tokens).with_decoration(Some(chrome.clone()));
        assert!(look_bar.active_panel_decoration().is_none());
        assert!(look_bar.active_bar_decoration_effects(false).is_some());
        assert!(look_bar.active_bar_decoration_effects(true).is_some());
        assert!(look_bar.active_bar_decoration_border(false).is_none());
        assert!(look_bar.active_bar_decoration_border(true).is_none());
        assert_eq!(look_bar.bar_shadow_bleed_px(false, false), 46.0);
        assert_eq!(look_bar.bar_shadow_bleed_px(true, false), 46.0);
        // Transparent bar suppresses bleed even when bar_decoration_effects is true.
        assert_eq!(look_bar.bar_shadow_bleed_px(false, true), 0.0);
        assert_eq!(look_bar.bar_shadow_bleed_px(true, true), 0.0);

        // #92 only (`shell_inherit_decorations = true`): panels & floating bar inherit full
        // borders + effects, while docked bar gets NEITHER 4-sided borders NOR decoration bleed.
        let mut shell_only_tokens = SemanticTokens::dark_default();
        shell_only_tokens.effects.shell_inherit_decorations = true;
        let look_shell =
            KylverLook::from_tokens(&shell_only_tokens).with_decoration(Some(chrome.clone()));
        assert!(look_shell.active_panel_decoration().is_some());
        assert!(look_shell.active_bar_decoration_effects(false).is_none());
        assert!(look_shell.active_bar_decoration_effects(true).is_some());
        assert!(look_shell.active_bar_decoration_border(false).is_none());
        assert!(look_shell.active_bar_decoration_border(true).is_some());
        assert_eq!(look_shell.bar_shadow_bleed_px(false, false), 0.0);
        assert_eq!(look_shell.bar_shadow_bleed_px(true, false), 46.0);
        assert_eq!(look_shell.bar_shadow_bleed_px(true, true), 0.0);
        assert_eq!(look_shell.panel_corner_radius(12.0), 10.0);
        assert_eq!(look_shell.panel_corner_radius(0.0), 0.0);

        // Both enabled: docked bar gets shadow/glow bleed (#63) without 4-sided borders, floating
        // bar gets full borders + effects (#92).
        let mut both_tokens = SemanticTokens::dark_default();
        both_tokens.effects.bar_decoration_effects = true;
        both_tokens.effects.shell_inherit_decorations = true;
        let look_both = KylverLook::from_tokens(&both_tokens).with_decoration(Some(chrome));
        assert!(look_both.active_panel_decoration().is_some());
        assert!(look_both.active_bar_decoration_effects(false).is_some());
        assert!(look_both.active_bar_decoration_border(false).is_none());
        assert!(look_both.active_bar_decoration_effects(true).is_some());
        assert!(look_both.active_bar_decoration_border(true).is_some());
        assert_eq!(look_both.bar_shadow_bleed_px(false, false), 46.0);
        assert_eq!(look_both.bar_shadow_bleed_px(true, false), 46.0);
    }
}
