//! Pure-Rust declarative window decoration intermediate representation (IR), rule cascade
//! evaluator, sanitization caps, and built-in fallback specification.
//!
//! Shared across `kylver-luau` (`.luau` spec lowering), `kylver-ssd` (token resolution, spring
//! animation, and Rune instance compilation), and `kylver-compositor`. Stays 100% pure Layer 0
//! with zero Smithay, Vulkan, Rune, or `mlua` dependencies.

use kylver_tokens::Rgba;

use crate::{DecorationStyle, TabPosition, TabStripSpec, WindowId};

/// Maximum number of stacked border rings allowed per window decoration.
pub const MAX_DECORATION_BORDERS: usize = 4;
/// Maximum number of stacked drop-shadow layers allowed per window decoration.
pub const MAX_DECORATION_SHADOWS: usize = 4;
/// Maximum number of stacked outer/inner glow layers allowed per window decoration.
pub const MAX_DECORATION_GLOWS: usize = 4;
/// Maximum number of color stops allowed per border gradient.
pub const MAX_DECORATION_GRADIENT_STOPS: usize = 8;
/// Maximum number of declarative `rules` entries compiled from a single decoration pack.
pub const MAX_DECORATION_RULES: usize = 64;
/// Maximum border width in logical pixels.
pub const MAX_BORDER_WIDTH_PX: f32 = 32.0;
/// Maximum Gaussian blur radius in logical pixels for shadows and glow.
pub const MAX_BLUR_PX: f32 = 64.0;
/// Maximum positive spread in logical pixels.
pub const MAX_SPREAD_PX: f32 = 32.0;
/// Minimum negative spread in logical pixels.
pub const MIN_SPREAD_PX: f32 = -24.0;
/// Maximum shadow/glow X/Y offset magnitude in logical pixels.
pub const MAX_OFFSET_PX: f32 = 64.0;
/// Maximum corner radius in logical pixels.
pub const MAX_RADIUS_PX: f32 = 64.0;
/// Maximum outward decoration bleed beyond a window's logical bounds.
pub const MAX_BLEED_PX: f32 = 96.0;

/// Color specification referencing either a live semantic theme token or a literal RGBA color.
#[derive(Debug, Clone, PartialEq)]
pub enum ColorRef {
    /// Semantic token lookup (e.g. `"border.accent"`, `"surface.accent"`, `"text.warning"`),
    /// optionally overriding alpha and applying an OKLab lightness shift (`-0.5..=0.5`).
    Token {
        /// Canonical semantic token name.
        name: String,
        /// Optional explicit alpha override in `[0.0, 1.0]`.
        alpha: Option<f32>,
        /// Optional OKLab lightness delta in `[-0.5, 0.5]`.
        lighten: f32,
    },
    /// Concrete sRGB RGBA color literal.
    Rgba(Rgba),
}

impl ColorRef {
    /// Creates a plain semantic token color reference.
    #[must_use]
    pub fn token(name: impl Into<String>) -> Self {
        Self::Token {
            name: name.into(),
            alpha: None,
            lighten: 0.0,
        }
    }

    /// Creates a semantic token color reference with an explicit alpha multiplier/override.
    #[must_use]
    pub fn token_alpha(name: impl Into<String>, alpha: f32) -> Self {
        Self::Token {
            name: name.into(),
            alpha: Some(clamp_finite(alpha, 0.0, 1.0, 1.0)),
            lighten: 0.0,
        }
    }

    /// Creates a literal sRGB color reference.
    #[must_use]
    pub const fn rgba(color: Rgba) -> Self {
        Self::Rgba(color)
    }

    /// Returns a sanitized copy with finite clamped modifiers.
    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Token {
                name,
                alpha,
                lighten,
            } => Self::Token {
                name: name.trim().to_owned(),
                alpha: alpha.map(|a| clamp_finite(a, 0.0, 1.0, 1.0)),
                lighten: clamp_finite(lighten, -0.5, 0.5, 0.0),
            },
            Self::Rgba(c) => Self::Rgba(Rgba {
                r: clamp_finite(c.r, 0.0, 1.0, 0.0),
                g: clamp_finite(c.g, 0.0, 1.0, 0.0),
                b: clamp_finite(c.b, 0.0, 1.0, 0.0),
                a: clamp_finite(c.a, 0.0, 1.0, 1.0),
            }),
        }
    }
}

/// How corner radius values are sourced before applying theme roundness.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadiusKind {
    /// Explicit per-corner radii `[top_left, top_right, bottom_right, bottom_left]` in logical px.
    Fixed([f32; 4]),
    /// Derived from `SemanticTokens::base_radius * scale`.
    TokenScaled {
        /// Multiplier applied to `tokens.base_radius`.
        scale: f32,
    },
}

/// Declarative corner radius specification for both client corner rounding and decoration frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerRadiusSpec {
    /// Base radius source (fixed corners or token-scaled).
    pub kind: RadiusKind,
    /// When `true`, uses Rune's continuous/squircle corner curve.
    pub continuous: bool,
    /// When `true`, scales the base radius by `SemanticTokens::roundness` (`0–200%`).
    pub scale_with_roundness: bool,
}

impl Default for CornerRadiusSpec {
    fn default() -> Self {
        Self {
            kind: RadiusKind::TokenScaled { scale: 2.0 },
            continuous: true,
            scale_with_roundness: true,
        }
    }
}

impl CornerRadiusSpec {
    /// Square zero-radius corners.
    #[must_use]
    pub const fn zero() -> Self {
        Self {
            kind: RadiusKind::Fixed([0.0; 4]),
            continuous: false,
            scale_with_roundness: false,
        }
    }

    /// Uniform fixed radius in logical pixels (scaled by theme roundness by default).
    #[must_use]
    pub const fn uniform(radius: f32) -> Self {
        Self {
            kind: RadiusKind::Fixed([radius; 4]),
            continuous: true,
            scale_with_roundness: true,
        }
    }

    /// Returns a sanitized copy with finite clamped radii.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let kind = match self.kind {
            RadiusKind::Fixed(r) => RadiusKind::Fixed([
                clamp_finite(r[0], 0.0, MAX_RADIUS_PX, 0.0),
                clamp_finite(r[1], 0.0, MAX_RADIUS_PX, 0.0),
                clamp_finite(r[2], 0.0, MAX_RADIUS_PX, 0.0),
                clamp_finite(r[3], 0.0, MAX_RADIUS_PX, 0.0),
            ]),
            RadiusKind::TokenScaled { scale } => RadiusKind::TokenScaled {
                scale: clamp_finite(scale, 0.0, 16.0, 2.0),
            },
        };
        Self {
            kind,
            continuous: self.continuous,
            scale_with_roundness: self.scale_with_roundness,
        }
    }
}

/// Alignment of a border ring relative to the window's logical client rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BorderPlacement {
    /// Drawn completely outside the client rectangle (default; never obscures client edges).
    #[default]
    Outside,
    /// Centered straddling the client rectangle edge (half outside, half inside).
    Center,
    /// Drawn strictly inside the client rectangle edge.
    Inside,
}

/// Uniform or per-side border stroke widths in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BorderWidths {
    /// Identical stroke width on all four edges.
    Uniform(f32),
    /// Independent `[top, right, bottom, left]` widths in logical pixels.
    Sides {
        /// Top edge border width.
        top: f32,
        /// Right edge border width.
        right: f32,
        /// Bottom edge border width.
        bottom: f32,
        /// Left edge border width.
        left: f32,
    },
}

impl Default for BorderWidths {
    fn default() -> Self {
        Self::Uniform(2.0)
    }
}

impl BorderWidths {
    /// Returns `[top, right, bottom, left]` edge widths.
    #[must_use]
    pub const fn as_trbl(self) -> [f32; 4] {
        match self {
            Self::Uniform(w) => [w, w, w, w],
            Self::Sides {
                top,
                right,
                bottom,
                left,
            } => [top, right, bottom, left],
        }
    }

    /// Returns the widest edge width.
    #[must_use]
    pub fn max_width(self) -> f32 {
        let [t, r, b, l] = self.as_trbl();
        t.max(r).max(b).max(l).max(0.0)
    }

    /// Returns `true` if all four sides share the same width.
    #[must_use]
    pub fn is_uniform(self) -> bool {
        match self {
            Self::Uniform(_) => true,
            Self::Sides {
                top,
                right,
                bottom,
                left,
            } => {
                (top - right).abs() < 1e-4
                    && (top - bottom).abs() < 1e-4
                    && (top - left).abs() < 1e-4
            }
        }
    }

    /// Returns a sanitized copy with widths clamped to `[0.0, MAX_BORDER_WIDTH_PX]`.
    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Uniform(w) => Self::Uniform(clamp_finite(w, 0.0, MAX_BORDER_WIDTH_PX, 0.0)),
            Self::Sides {
                top,
                right,
                bottom,
                left,
            } => Self::Sides {
                top: clamp_finite(top, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
                right: clamp_finite(right, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
                bottom: clamp_finite(bottom, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
                left: clamp_finite(left, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
            },
        }
    }
}

/// Geometry mode for a border ring gradient.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GradientKind {
    /// Directional linear gradient along `angle_deg` (`0°` = top-to-bottom / `180°` = vertical).
    #[default]
    Linear,
    /// Conic sweep around the window center starting at `angle_deg`.
    Conic,
}

/// Single color stop inside a [`BorderGradientSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct GradientStopSpec {
    /// Normalized stop position in `[0.0, 1.0]`.
    pub pos: f32,
    /// Stop color reference.
    pub color: ColorRef,
}

/// Multi-stop linear or conic gradient specification for a border ring.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderGradientSpec {
    /// Linear or conic gradient mode.
    pub kind: GradientKind,
    /// Base gradient angle in degrees (`0°` = right, `90°` = down, `45°` = diagonal).
    pub angle_deg: f32,
    /// Optional continuous rotation speed in degrees per second (`0.0` = static).
    pub speed_deg_per_sec: f32,
    /// Ordered gradient color stops (clamped to `2..=MAX_DECORATION_GRADIENT_STOPS`).
    pub stops: Vec<GradientStopSpec>,
}

impl BorderGradientSpec {
    /// Returns a sanitized copy with finite angles, bounded stop count, and sorted positions.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.angle_deg = if self.angle_deg.is_finite() {
            self.angle_deg.rem_euclid(360.0)
        } else {
            90.0
        };
        self.speed_deg_per_sec = clamp_finite(self.speed_deg_per_sec, -720.0, 720.0, 0.0);
        self.stops.truncate(MAX_DECORATION_GRADIENT_STOPS);
        for stop in &mut self.stops {
            stop.pos = clamp_finite(stop.pos, 0.0, 1.0, 0.0);
            stop.color = stop.color.clone().sanitized();
        }
        self.stops.sort_by(|a, b| {
            a.pos
                .partial_cmp(&b.pos)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self
    }
}

/// Fill paint for a border ring.
#[derive(Debug, Clone, PartialEq)]
pub enum BorderPaint {
    /// Single solid color.
    Solid(ColorRef),
    /// Multi-stop linear or conic gradient.
    Gradient(BorderGradientSpec),
}

impl BorderPaint {
    /// Returns a sanitized copy of this paint.
    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Solid(c) => Self::Solid(c.sanitized()),
            Self::Gradient(g) => {
                let g = g.sanitized();
                if g.stops.len() < 2 {
                    let fallback = g
                        .stops
                        .into_iter()
                        .next()
                        .map_or_else(|| ColorRef::token("border.base"), |s| s.color);
                    Self::Solid(fallback)
                } else {
                    Self::Gradient(g)
                }
            }
        }
    }
}

/// Optional dashed stroke configuration for a border ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderDashSpec {
    /// Dash length along the perimeter in logical pixels.
    pub dash: f32,
    /// Gap length along the perimeter in logical pixels.
    pub gap: f32,
    /// Initial phase offset along the perimeter in logical pixels.
    pub phase: f32,
    /// Optional marching animation speed in logical pixels per second (`0.0` = static).
    pub speed: f32,
}

impl BorderDashSpec {
    /// Returns a sanitized copy with positive dash/gap lengths and bounded speed.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            dash: clamp_finite(self.dash, 1.0, 256.0, 8.0),
            gap: clamp_finite(self.gap, 1.0, 256.0, 6.0),
            phase: if self.phase.is_finite() {
                self.phase
            } else {
                0.0
            },
            speed: clamp_finite(self.speed, -512.0, 512.0, 0.0),
        }
    }
}

/// Declarative specification of a single border ring around a window.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderLayerSpec {
    /// Whether this border ring is rendered.
    pub enabled: bool,
    /// Uniform or per-side border widths.
    pub widths: BorderWidths,
    /// Alignment relative to the client rectangle (`outside`, `center`, `inside`).
    pub placement: BorderPlacement,
    /// Radial inset offset in logical pixels (positive moves inward, negative outward).
    pub inset: f32,
    /// Solid or gradient border paint.
    pub paint: BorderPaint,
    /// Optional dash pattern (`None` = continuous solid/gradient ring).
    pub dash: Option<BorderDashSpec>,
    /// Ring opacity multiplier in `[0.0, 1.0]`.
    pub opacity: f32,
}

impl Default for BorderLayerSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            widths: BorderWidths::Uniform(2.0),
            placement: BorderPlacement::Outside,
            inset: 0.0,
            paint: BorderPaint::Solid(ColorRef::token("border.subtle")),
            dash: None,
            opacity: 1.0,
        }
    }
}

impl BorderLayerSpec {
    /// Returns a sanitized copy with clamped dimensions and opacity.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            widths: self.widths.sanitized(),
            placement: self.placement,
            inset: clamp_finite(self.inset, -32.0, 32.0, 0.0),
            paint: self.paint.sanitized(),
            dash: self.dash.map(BorderDashSpec::sanitized),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 1.0),
        }
    }
}

/// Declarative specification of an analytic Gaussian drop shadow behind a window.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowLayerSpec {
    /// Whether this shadow layer is rendered.
    pub enabled: bool,
    /// Horizontal offset in logical pixels.
    pub x: f32,
    /// Vertical offset in logical pixels.
    pub y: f32,
    /// Gaussian blur radius in logical pixels (`0..=64`).
    pub blur: f32,
    /// Spread expansion/contraction in logical pixels (`-24..=32`).
    pub spread: f32,
    /// Shadow color reference.
    pub color: ColorRef,
    /// Shadow opacity multiplier in `[0.0, 1.0]`.
    pub opacity: f32,
    /// When `true` (default), clears the window interior so translucent terminals stay clean.
    pub punch_out: bool,
}

impl Default for ShadowLayerSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            x: 0.0,
            y: 8.0,
            blur: 20.0,
            spread: 0.0,
            color: ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
            opacity: 0.38,
            punch_out: true,
        }
    }
}

impl ShadowLayerSpec {
    /// Returns a sanitized copy with finite clamped values.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            x: clamp_finite(self.x, -MAX_OFFSET_PX, MAX_OFFSET_PX, 0.0),
            y: clamp_finite(self.y, -MAX_OFFSET_PX, MAX_OFFSET_PX, 0.0),
            blur: clamp_finite(self.blur, 0.0, MAX_BLUR_PX, 0.0),
            spread: clamp_finite(self.spread, MIN_SPREAD_PX, MAX_SPREAD_PX, 0.0),
            color: self.color.sanitized(),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 0.38),
            punch_out: self.punch_out,
        }
    }
}

/// Whether a glow layer renders outside the window (halo) or inside the border edge (rim light).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GlowPlacement {
    /// Luminous outer halo rendered in the underlay pass (`KIND_SHADOW` with interior punch-out).
    #[default]
    Outer,
    /// Luminous inner rim/bevel rendered in the overlay pass (`KIND_INSET`).
    Inner,
}

/// Optional sinusoidal breathing animation for a glow layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowPulseSpec {
    /// Full oscillation period in seconds (`0.2..=60.0`).
    pub period_secs: f32,
    /// Minimum opacity multiplier during the pulse cycle (`0.0..=1.0`).
    pub min_opacity: f32,
    /// Maximum opacity multiplier during the pulse cycle (`0.0..=1.0`).
    pub max_opacity: f32,
}

impl GlowPulseSpec {
    /// Returns a sanitized copy with bounded period and ordered opacity range.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let min_op = clamp_finite(self.min_opacity, 0.0, 1.0, 0.15);
        let max_op = clamp_finite(self.max_opacity, 0.0, 1.0, 0.35);
        Self {
            period_secs: clamp_finite(self.period_secs, 0.2, 60.0, 3.0),
            min_opacity: min_op.min(max_op),
            max_opacity: min_op.max(max_op),
        }
    }
}

/// Declarative specification of a luminous outer halo or inner rim glow.
#[derive(Debug, Clone, PartialEq)]
pub struct GlowLayerSpec {
    /// Whether this glow layer is rendered.
    pub enabled: bool,
    /// Outer halo vs. inner rim placement.
    pub placement: GlowPlacement,
    /// Horizontal offset in logical pixels.
    pub x: f32,
    /// Vertical offset in logical pixels.
    pub y: f32,
    /// Gaussian blur radius in logical pixels (`0..=64`).
    pub blur: f32,
    /// Spread expansion/contraction in logical pixels (`-24..=32`).
    pub spread: f32,
    /// Glow color reference.
    pub color: ColorRef,
    /// Base glow opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Optional breathing pulse animation.
    pub pulse: Option<GlowPulseSpec>,
}

impl Default for GlowLayerSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            placement: GlowPlacement::Outer,
            x: 0.0,
            y: 0.0,
            blur: 18.0,
            spread: 1.0,
            color: ColorRef::token("surface.accent"),
            opacity: 0.26,
            pulse: None,
        }
    }
}

impl GlowLayerSpec {
    /// Returns a sanitized copy with finite clamped values.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            placement: self.placement,
            x: clamp_finite(self.x, -MAX_OFFSET_PX, MAX_OFFSET_PX, 0.0),
            y: clamp_finite(self.y, -MAX_OFFSET_PX, MAX_OFFSET_PX, 0.0),
            blur: clamp_finite(self.blur, 0.0, MAX_BLUR_PX, 0.0),
            spread: clamp_finite(self.spread, MIN_SPREAD_PX, MAX_SPREAD_PX, 0.0),
            color: self.color.sanitized(),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 0.26),
            pulse: self.pulse.map(GlowPulseSpec::sanitized),
        }
    }
}

/// Spring transition configuration for smooth focus/grab/float decoration changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationTransitionSpec {
    /// Enables spring interpolation between resolved decoration states (also gated by
    /// `tokens.motion.animations_enabled`).
    pub enabled: bool,
    /// Optional override for spring stiffness (defaults to `tokens.motion.spring_stiffness`).
    pub stiffness: Option<f32>,
    /// Optional override for spring damping (defaults to `tokens.motion.spring_damping`).
    pub damping: Option<f32>,
}

impl Default for DecorationTransitionSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            stiffness: None,
            damping: None,
        }
    }
}

impl DecorationTransitionSpec {
    /// Returns a sanitized copy with safe positive spring constants.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            stiffness: self.stiffness.map(|s| clamp_finite(s, 10.0, 5000.0, 420.0)),
            damping: self.damping.map(|d| clamp_finite(d, 1.0, 500.0, 34.0)),
        }
    }
}

/// Complete declarative decoration specification for a single window state.
///
/// Designed for v1 borders, shadows, and glow with room to add optional v2 titlebar/tab-strip
/// chrome without breaking existing `.luau` packs.
#[derive(Debug, Clone, PartialEq)]
pub struct DecorationSpec {
    /// Master enable switch for this window (e.g. `false` for fullscreen windows).
    pub enabled: bool,
    /// Corner radius configuration shared by client corner rounding and decoration frames.
    pub radius: CornerRadiusSpec,
    /// Stacked border rings (outer-to-inner, capped at [`MAX_DECORATION_BORDERS`]).
    pub borders: Vec<BorderLayerSpec>,
    /// Stacked drop-shadow layers (capped at [`MAX_DECORATION_SHADOWS`]).
    pub shadows: Vec<ShadowLayerSpec>,
    /// Stacked outer/inner glow layers (capped at [`MAX_DECORATION_GLOWS`]).
    pub glows: Vec<GlowLayerSpec>,
    /// Spring transition physics between state changes.
    pub transition: DecorationTransitionSpec,
}

impl Default for DecorationSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            radius: CornerRadiusSpec::default(),
            borders: vec![BorderLayerSpec::default()],
            shadows: vec![ShadowLayerSpec::default()],
            glows: Vec::new(),
            transition: DecorationTransitionSpec::default(),
        }
    }
}

impl DecorationSpec {
    /// Disabled empty decoration spec (no border, shadow, glow, or corner rounding).
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            radius: CornerRadiusSpec::zero(),
            borders: Vec::new(),
            shadows: Vec::new(),
            glows: Vec::new(),
            transition: DecorationTransitionSpec {
                enabled: false,
                stiffness: None,
                damping: None,
            },
        }
    }

    /// Applies a sparse [`DecorationPatch`] in place.
    pub fn apply_patch(&mut self, patch: &DecorationPatch) {
        if let Some(enabled) = patch.enabled {
            self.enabled = enabled;
        }
        if let Some(radius) = patch.radius {
            self.radius = radius;
        }
        if let Some(borders) = &patch.borders {
            self.borders.clone_from(borders);
        }
        if let Some(shadows) = &patch.shadows {
            self.shadows.clone_from(shadows);
        }
        if let Some(glows) = &patch.glows {
            self.glows.clone_from(glows);
        }
        if let Some(transition) = patch.transition {
            self.transition = transition;
        }
    }

    /// Enforces hard structural caps and clamps every numeric field into finite safe bounds.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.radius = self.radius.sanitized();
        self.borders.truncate(MAX_DECORATION_BORDERS);
        self.borders = self
            .borders
            .into_iter()
            .map(BorderLayerSpec::sanitized)
            .collect();
        self.shadows.truncate(MAX_DECORATION_SHADOWS);
        self.shadows = self
            .shadows
            .into_iter()
            .map(ShadowLayerSpec::sanitized)
            .collect();
        self.glows.truncate(MAX_DECORATION_GLOWS);
        self.glows = self
            .glows
            .into_iter()
            .map(GlowLayerSpec::sanitized)
            .collect();
        self.transition = self.transition.sanitized();
        self
    }
}

/// Sparse partial decoration override produced by matching rules or dynamic `resolve(ctx)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecorationPatch {
    /// Optional master enable override.
    pub enabled: Option<bool>,
    /// Optional corner radius override.
    pub radius: Option<CornerRadiusSpec>,
    /// Optional full replacement for the border layer list.
    pub borders: Option<Vec<BorderLayerSpec>>,
    /// Optional full replacement for the drop-shadow layer list.
    pub shadows: Option<Vec<ShadowLayerSpec>>,
    /// Optional full replacement for the glow layer list.
    pub glows: Option<Vec<GlowLayerSpec>>,
    /// Optional spring transition override.
    pub transition: Option<DecorationTransitionSpec>,
}

impl DecorationPatch {
    /// Returns a sanitized copy enforcing structural caps and finite clamping.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.radius = self.radius.map(CornerRadiusSpec::sanitized);
        if let Some(mut borders) = self.borders {
            borders.truncate(MAX_DECORATION_BORDERS);
            self.borders = Some(
                borders
                    .into_iter()
                    .map(BorderLayerSpec::sanitized)
                    .collect(),
            );
        }
        if let Some(mut shadows) = self.shadows {
            shadows.truncate(MAX_DECORATION_SHADOWS);
            self.shadows = Some(
                shadows
                    .into_iter()
                    .map(ShadowLayerSpec::sanitized)
                    .collect(),
            );
        }
        if let Some(mut glows) = self.glows {
            glows.truncate(MAX_DECORATION_GLOWS);
            self.glows = Some(glows.into_iter().map(GlowLayerSpec::sanitized).collect());
        }
        self.transition = self.transition.map(DecorationTransitionSpec::sanitized);
        self
    }
}

/// Case-insensitive exact or `*`-wildcard string matcher used in [`RulePredicate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringMatcher {
    pattern: String,
    has_wildcard: bool,
}

impl StringMatcher {
    /// Constructs a matcher from a pattern string (`*` matches any substring).
    #[must_use]
    pub fn new(pattern: impl Into<String>) -> Self {
        let pattern = pattern.into();
        let has_wildcard = pattern.contains('*');
        Self {
            pattern,
            has_wildcard,
        }
    }

    /// Returns the raw pattern text.
    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Returns `true` if `candidate` matches this pattern (ASCII case-insensitive).
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        if !self.has_wildcard {
            return candidate.eq_ignore_ascii_case(&self.pattern);
        }
        wildcard_match_ascii_icase(&self.pattern, candidate)
    }
}

/// Declarative `when` predicate evaluated against a [`WindowDecorationContext`].
///
/// Every `Some(...)` condition must match (logical AND); list fields match if any entry in the
/// list matches (logical OR).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulePredicate {
    /// Matches window focus state.
    pub focused: Option<bool>,
    /// Matches whether the window is actively being pointer-grabbed (moved/resized).
    pub grabbed: Option<bool>,
    /// Matches whether the window is the active tiled drag-and-drop swap target.
    pub drop_target: Option<bool>,
    /// Matches floating window state.
    pub floating: Option<bool>,
    /// Matches tiled window state (`!floating && !fullscreen`).
    pub tiled: Option<bool>,
    /// Matches fullscreen window state.
    pub fullscreen: Option<bool>,
    /// Matches urgency/attention state.
    pub urgent: Option<bool>,
    /// Matches whether this is the sole visible window on its workspace (`window_count == 1`).
    pub solo: Option<bool>,
    /// Matches whether this window is backed by XWayland.
    pub xwayland: Option<bool>,
    /// Matches active theme light/dark polarity.
    pub is_light: Option<bool>,
    /// Matches any of the listed layout-emitted [`DecorationStyle`] hints.
    pub decoration_styles: Option<Vec<DecorationStyle>>,
    /// Matches any of the listed active workspace layout plugin IDs.
    pub layout_ids: Option<Vec<StringMatcher>>,
    /// Matches any of the listed Wayland `app_id` / X11 `class` patterns.
    pub app_ids: Option<Vec<StringMatcher>>,
    /// Matches any of the listed window title patterns.
    pub titles: Option<Vec<StringMatcher>>,
    /// Matches any of the listed 1-based workspace IDs.
    pub workspaces: Option<Vec<u32>>,
}

impl RulePredicate {
    /// Evaluates whether this predicate matches `ctx`.
    #[must_use]
    pub fn matches(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if self.focused.is_some_and(|v| v != ctx.focused) {
            return false;
        }
        if self.grabbed.is_some_and(|v| v != ctx.grabbed) {
            return false;
        }
        if self.drop_target.is_some_and(|v| v != ctx.drop_target) {
            return false;
        }
        if self.floating.is_some_and(|v| v != ctx.floating) {
            return false;
        }
        let is_tiled = !ctx.floating && !ctx.fullscreen;
        if self.tiled.is_some_and(|v| v != is_tiled) {
            return false;
        }
        if self.fullscreen.is_some_and(|v| v != ctx.fullscreen) {
            return false;
        }
        if self.urgent.is_some_and(|v| v != ctx.urgent) {
            return false;
        }
        let is_solo = ctx.window_count == 1;
        if self.solo.is_some_and(|v| v != is_solo) {
            return false;
        }
        if self.xwayland.is_some_and(|v| v != ctx.xwayland) {
            return false;
        }
        if self.is_light.is_some_and(|v| v != ctx.is_light) {
            return false;
        }
        if let Some(styles) = &self.decoration_styles
            && !styles.contains(&ctx.decoration_style)
        {
            return false;
        }
        if let Some(layouts) = &self.layout_ids
            && !layouts.iter().any(|m| m.matches(ctx.layout_id))
        {
            return false;
        }
        if let Some(app_ids) = &self.app_ids
            && !app_ids.iter().any(|m| m.matches(ctx.app_id))
        {
            return false;
        }
        if let Some(titles) = &self.titles
            && !titles.iter().any(|m| m.matches(ctx.title))
        {
            return false;
        }
        if let Some(workspaces) = &self.workspaces
            && !workspaces.contains(&ctx.workspace)
        {
            return false;
        }
        true
    }
}

/// Ordered conditional rule inside a [`CompiledDecorationSet`].
#[derive(Debug, Clone, PartialEq)]
pub struct DecorationRule {
    /// Predicate deciding whether `patch` applies to a window.
    pub when: RulePredicate,
    /// Sparse override merged onto the running [`DecorationSpec`] when `when` matches.
    pub patch: DecorationPatch,
}

/// Pure-Rust compiled cascade (`base` + ordered `rules`) evaluated with zero Luau overhead.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledDecorationSet {
    /// Default base specification before any conditional rule matches.
    pub base: DecorationSpec,
    /// Ordered rules evaluated top-to-bottom (later matching rules override earlier ones).
    pub rules: Vec<DecorationRule>,
}

impl Default for CompiledDecorationSet {
    fn default() -> Self {
        Self::builtin_default()
    }
}

impl CompiledDecorationSet {
    /// Evaluates `base` plus every matching rule in order for `ctx` and returns a sanitized
    /// [`DecorationSpec`].
    #[must_use]
    pub fn evaluate(&self, ctx: &WindowDecorationContext<'_>) -> DecorationSpec {
        let mut spec = self.base.clone();
        for rule in &self.rules {
            if rule.when.matches(ctx) {
                spec.apply_patch(&rule.patch);
            }
        }
        spec.sanitized()
    }

    /// Returns a sanitized copy enforcing rule count and layer caps.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.base = self.base.sanitized();
        self.rules.truncate(MAX_DECORATION_RULES);
        for rule in &mut self.rules {
            rule.patch = rule.patch.clone().sanitized();
        }
        self
    }

    /// Built-in Rust fallback decoration set used when no `.luau` decoration pack is loaded or
    /// when a plugin errors.
    #[must_use]
    pub fn builtin_default() -> Self {
        Self {
            base: DecorationSpec {
                enabled: true,
                radius: CornerRadiusSpec {
                    kind: RadiusKind::TokenScaled { scale: 2.0 },
                    continuous: true,
                    scale_with_roundness: true,
                },
                borders: vec![BorderLayerSpec {
                    enabled: true,
                    widths: BorderWidths::Uniform(2.0),
                    placement: BorderPlacement::Outside,
                    inset: 0.0,
                    paint: BorderPaint::Solid(ColorRef::token("border.subtle")),
                    dash: None,
                    opacity: 1.0,
                }],
                shadows: vec![ShadowLayerSpec {
                    enabled: true,
                    x: 0.0,
                    y: 8.0,
                    blur: 20.0,
                    spread: 0.0,
                    color: ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
                    opacity: 0.38,
                    punch_out: true,
                }],
                glows: Vec::new(),
                transition: DecorationTransitionSpec::default(),
            },
            rules: vec![
                DecorationRule {
                    when: RulePredicate {
                        focused: Some(true),
                        ..RulePredicate::default()
                    },
                    patch: DecorationPatch {
                        borders: Some(vec![BorderLayerSpec {
                            enabled: true,
                            widths: BorderWidths::Uniform(2.0),
                            placement: BorderPlacement::Outside,
                            inset: 0.0,
                            paint: BorderPaint::Solid(ColorRef::token("border.accent")),
                            dash: None,
                            opacity: 1.0,
                        }]),
                        glows: Some(vec![
                            GlowLayerSpec {
                                enabled: true,
                                placement: GlowPlacement::Outer,
                                x: 0.0,
                                y: 0.0,
                                blur: 18.0,
                                spread: 1.0,
                                color: ColorRef::token("surface.accent"),
                                opacity: 0.26,
                                pulse: None,
                            },
                            GlowLayerSpec {
                                enabled: true,
                                placement: GlowPlacement::Inner,
                                x: 0.0,
                                y: 0.0,
                                blur: 4.0,
                                spread: 0.0,
                                color: ColorRef::token("border.accent"),
                                opacity: 0.14,
                                pulse: None,
                            },
                        ]),
                        ..DecorationPatch::default()
                    },
                },
                DecorationRule {
                    when: RulePredicate {
                        grabbed: Some(true),
                        ..RulePredicate::default()
                    },
                    patch: DecorationPatch {
                        borders: Some(vec![BorderLayerSpec {
                            enabled: true,
                            widths: BorderWidths::Uniform(3.0),
                            placement: BorderPlacement::Outside,
                            inset: 0.0,
                            paint: BorderPaint::Solid(ColorRef::token("text.warning")),
                            dash: None,
                            opacity: 1.0,
                        }]),
                        shadows: Some(vec![ShadowLayerSpec {
                            enabled: true,
                            x: 0.0,
                            y: 16.0,
                            blur: 32.0,
                            spread: 2.0,
                            color: ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
                            opacity: 0.55,
                            punch_out: true,
                        }]),
                        glows: Some(vec![GlowLayerSpec {
                            enabled: true,
                            placement: GlowPlacement::Outer,
                            x: 0.0,
                            y: 0.0,
                            blur: 22.0,
                            spread: 2.0,
                            color: ColorRef::token("text.warning"),
                            opacity: 0.32,
                            pulse: None,
                        }]),
                        ..DecorationPatch::default()
                    },
                },
                DecorationRule {
                    when: RulePredicate {
                        drop_target: Some(true),
                        ..RulePredicate::default()
                    },
                    patch: DecorationPatch {
                        borders: Some(vec![BorderLayerSpec {
                            enabled: true,
                            widths: BorderWidths::Uniform(3.0),
                            placement: BorderPlacement::Outside,
                            inset: 0.0,
                            paint: BorderPaint::Solid(ColorRef::token("text.success")),
                            dash: None,
                            opacity: 1.0,
                        }]),
                        glows: Some(vec![
                            GlowLayerSpec {
                                enabled: true,
                                placement: GlowPlacement::Outer,
                                x: 0.0,
                                y: 0.0,
                                blur: 18.0,
                                spread: 1.5,
                                color: ColorRef::token("text.success"),
                                opacity: 0.30,
                                pulse: Some(GlowPulseSpec {
                                    period_secs: 1.8,
                                    min_opacity: 0.22,
                                    max_opacity: 0.38,
                                }),
                            },
                            GlowLayerSpec {
                                enabled: true,
                                placement: GlowPlacement::Inner,
                                x: 0.0,
                                y: 0.0,
                                blur: 6.0,
                                spread: 0.0,
                                color: ColorRef::token("text.success"),
                                opacity: 0.16,
                                pulse: None,
                            },
                        ]),
                        ..DecorationPatch::default()
                    },
                },
                DecorationRule {
                    when: RulePredicate {
                        floating: Some(true),
                        ..RulePredicate::default()
                    },
                    patch: DecorationPatch {
                        shadows: Some(vec![
                            ShadowLayerSpec {
                                enabled: true,
                                x: 0.0,
                                y: 14.0,
                                blur: 30.0,
                                spread: 0.0,
                                color: ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
                                opacity: 0.48,
                                punch_out: true,
                            },
                            ShadowLayerSpec {
                                enabled: true,
                                x: 0.0,
                                y: 3.0,
                                blur: 8.0,
                                spread: 0.0,
                                color: ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
                                opacity: 0.28,
                                punch_out: true,
                            },
                        ]),
                        ..DecorationPatch::default()
                    },
                },
                DecorationRule {
                    when: RulePredicate {
                        fullscreen: Some(true),
                        ..RulePredicate::default()
                    },
                    patch: DecorationPatch {
                        enabled: Some(false),
                        ..DecorationPatch::default()
                    },
                },
                DecorationRule {
                    when: RulePredicate {
                        decoration_styles: Some(vec![DecorationStyle::None]),
                        ..RulePredicate::default()
                    },
                    patch: DecorationPatch {
                        enabled: Some(false),
                        ..DecorationPatch::default()
                    },
                },
            ],
        }
    }
}

/// Snapshot of a managed window's state passed to decoration evaluators (`CompiledDecorationSet`
/// and optional Luau `resolve(ctx)` hooks).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowDecorationContext<'a> {
    /// Unique compositor window identifier.
    pub window_id: WindowId,
    /// Whether this window currently holds keyboard focus.
    pub focused: bool,
    /// Whether this window is actively grabbed (move/resize).
    pub grabbed: bool,
    /// Whether this window is the highlighted drop target during a tiled drag.
    pub drop_target: bool,
    /// Whether this window is floating rather than tiled.
    pub floating: bool,
    /// Whether this window is fullscreen.
    pub fullscreen: bool,
    /// Whether this window has an active urgency/attention hint.
    pub urgent: bool,
    /// Whether this window is backed by XWayland.
    pub xwayland: bool,
    /// Whether the active theme is light (`SemanticTokens::is_light`).
    pub is_light: bool,
    /// Layout-emitted decoration style hint from [`crate::WindowPose::decorations`].
    pub decoration_style: DecorationStyle,
    /// Active workspace's layout plugin ID (e.g. `"kylver.master"`).
    pub layout_id: &'a str,
    /// 1-based workspace ID owning this window.
    pub workspace: u32,
    /// Total number of visible windows on this window's workspace.
    pub window_count: usize,
    /// Wayland `app_id` or X11 `WM_CLASS` (empty when unset).
    pub app_id: &'a str,
    /// Window title (empty when unset).
    pub title: &'a str,
    /// Whether compositor overview mode is currently active.
    pub in_overview: bool,
    /// Whether this window is the currently selected card in overview mode.
    pub overview_selected: bool,
    /// Whether the pointer is currently hovering over this window card in overview mode.
    pub overview_hovered: bool,
    /// Current uniform visual scale applied to this window (`1.0` in normal mode).
    pub scale: f32,
    /// Optional tab indicator strip metadata emitted by a tabbed layout container.
    pub tab_strip: Option<&'a TabStripSpec>,
}

impl Default for WindowDecorationContext<'_> {
    fn default() -> Self {
        Self {
            window_id: WindowId(0),
            focused: false,
            grabbed: false,
            drop_target: false,
            floating: false,
            fullscreen: false,
            urgent: false,
            xwayland: false,
            is_light: false,
            decoration_style: DecorationStyle::TilingBorder,
            layout_id: crate::DEFAULT_LAYOUT_ID,
            workspace: 1,
            window_count: 1,
            app_id: "",
            title: "",
            in_overview: false,
            overview_selected: false,
            overview_hovered: false,
            scale: 1.0,
            tab_strip: None,
        }
    }
}

impl WindowDecorationContext<'_> {
    /// Computes a fast deterministic 64-bit FNV-1a fingerprint of every semantic field in this
    /// context (used to memoize dynamic Luau `resolve(ctx)` calls across frames).
    #[must_use]
    pub fn state_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix_u64 = |h: &mut u64, v: u64| {
            for b in v.to_le_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        let mix_str = |h: &mut u64, s: &str| {
            mix_u64(h, s.len() as u64);
            for &b in s.as_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };

        mix_u64(&mut h, self.window_id.0);
        let flags = u64::from(self.focused)
            | (u64::from(self.grabbed) << 1)
            | (u64::from(self.drop_target) << 2)
            | (u64::from(self.floating) << 3)
            | (u64::from(self.fullscreen) << 4)
            | (u64::from(self.urgent) << 5)
            | (u64::from(self.xwayland) << 6)
            | (u64::from(self.is_light) << 7)
            | (u64::from(self.window_count == 1) << 8)
            | (u64::from(self.in_overview) << 9)
            | (u64::from(self.overview_selected) << 10)
            | (u64::from(self.overview_hovered) << 11);
        mix_u64(&mut h, flags);
        mix_u64(
            &mut h,
            match self.decoration_style {
                DecorationStyle::None => 0,
                DecorationStyle::TilingBorder => 1,
                DecorationStyle::TabStrip => 2,
                DecorationStyle::FloatingTitlebar => 3,
            },
        );
        mix_u64(&mut h, u64::from(self.workspace));
        mix_u64(&mut h, self.window_count as u64);
        let quantized_scale = if self.scale.is_finite() {
            (self.scale.clamp(0.0, 10.0) * 1000.0).round() as u64
        } else {
            1000
        };
        mix_u64(&mut h, quantized_scale);
        if let Some(strip) = self.tab_strip {
            mix_u64(&mut h, 1);
            mix_u64(
                &mut h,
                match strip.position {
                    TabPosition::Left => 0,
                    TabPosition::Right => 1,
                    TabPosition::Top => 2,
                    TabPosition::Bottom => 3,
                },
            );
            mix_u64(&mut h, u64::from(strip.place_within_column));
            mix_u64(&mut h, strip.tabs.len() as u64);
            for tab in &strip.tabs {
                mix_u64(&mut h, tab.id.0);
                mix_u64(&mut h, u64::from(tab.active) | (u64::from(tab.urgent) << 1));
            }
        } else {
            mix_u64(&mut h, 0);
        }
        mix_str(&mut h, self.layout_id);
        mix_str(&mut h, self.app_id);
        mix_str(&mut h, self.title);
        h
    }
}

/// Pluggable window decoration provider implemented by both built-in Rust fallbacks and sandboxed
/// `.luau` decoration plugins.
pub trait DecorationProvider {
    /// Resolves the declarative [`DecorationSpec`] for `ctx` at `theme_revision`.
    fn resolve(&mut self, ctx: &WindowDecorationContext<'_>, theme_revision: u64)
    -> DecorationSpec;
}

impl DecorationProvider for CompiledDecorationSet {
    fn resolve(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        _theme_revision: u64,
    ) -> DecorationSpec {
        self.evaluate(ctx)
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn wildcard_match_ascii_icase(pattern: &str, text: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if pi < pat.len() && pat[pi].eq_ignore_ascii_case(&txt[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_default_cascade_resolves_window_states() {
        let set = CompiledDecorationSet::builtin_default();

        // Unfocused tiled window gets subtle border + default shadow + no glow
        let unfocused = WindowDecorationContext {
            window_id: WindowId(1),
            focused: false,
            ..WindowDecorationContext::default()
        };
        let u_spec = set.evaluate(&unfocused);
        assert!(u_spec.enabled);
        assert_eq!(u_spec.borders.len(), 1);
        assert_eq!(
            u_spec.borders[0].paint,
            BorderPaint::Solid(ColorRef::token("border.subtle"))
        );
        assert!(u_spec.glows.is_empty());

        // Focused window gains accent border + outer & inner glow
        let focused = WindowDecorationContext {
            focused: true,
            ..unfocused.clone()
        };
        let f_spec = set.evaluate(&focused);
        assert_eq!(
            f_spec.borders[0].paint,
            BorderPaint::Solid(ColorRef::token("border.accent"))
        );
        assert_eq!(f_spec.glows.len(), 2);
        assert_eq!(f_spec.glows[0].placement, GlowPlacement::Outer);
        assert_eq!(f_spec.glows[1].placement, GlowPlacement::Inner);

        // Drop target gets solid undashed accent border + breathing outer glow + inner rim glow
        let drop = WindowDecorationContext {
            drop_target: true,
            ..unfocused.clone()
        };
        let d_spec = set.evaluate(&drop);
        assert_eq!(d_spec.borders.len(), 1);
        assert!(d_spec.borders[0].dash.is_none());
        assert_eq!(d_spec.borders[0].widths, BorderWidths::Uniform(3.0));
        assert_eq!(
            d_spec.borders[0].paint,
            BorderPaint::Solid(ColorRef::token("text.success"))
        );
        assert_eq!(d_spec.glows.len(), 2);
        assert_eq!(d_spec.glows[0].placement, GlowPlacement::Outer);
        assert!(d_spec.glows[0].pulse.is_some());
        assert_eq!(d_spec.glows[1].placement, GlowPlacement::Inner);
        assert!(d_spec.glows[1].pulse.is_none());

        // Fullscreen disables decorations cleanly
        let fs = WindowDecorationContext {
            fullscreen: true,
            ..focused
        };
        assert!(!set.evaluate(&fs).enabled);
    }

    #[test]
    fn wildcard_matcher_handles_exact_prefix_suffix_and_contains() {
        assert!(StringMatcher::new("firefox").matches("Firefox"));
        assert!(!StringMatcher::new("firefox").matches("firefox-beta"));
        assert!(StringMatcher::new("org.kde.*").matches("org.kde.dolphin"));
        assert!(StringMatcher::new("*ghostty*").matches("com.mitchellh.ghostty"));
        assert!(StringMatcher::new("*").matches("anything"));
        assert!(!StringMatcher::new("alacritty*").matches("foot"));
    }

    #[test]
    fn sanitization_enforces_caps_and_clamps_non_finite_values() {
        let mut spec = DecorationSpec {
            enabled: true,
            radius: CornerRadiusSpec::uniform(f32::NAN),
            borders: (0..10)
                .map(|_| BorderLayerSpec {
                    widths: BorderWidths::Uniform(999.0),
                    opacity: f32::INFINITY,
                    ..BorderLayerSpec::default()
                })
                .collect(),
            shadows: (0..10)
                .map(|_| ShadowLayerSpec {
                    blur: 999.0,
                    x: -999.0,
                    spread: 500.0,
                    ..ShadowLayerSpec::default()
                })
                .collect(),
            glows: (0..10)
                .map(|_| GlowLayerSpec {
                    blur: f32::NEG_INFINITY,
                    ..GlowLayerSpec::default()
                })
                .collect(),
            transition: DecorationTransitionSpec {
                enabled: true,
                stiffness: Some(f32::NAN),
                damping: Some(-5.0),
            },
        };
        spec = spec.sanitized();

        assert_eq!(spec.borders.len(), MAX_DECORATION_BORDERS);
        assert_eq!(spec.shadows.len(), MAX_DECORATION_SHADOWS);
        assert_eq!(spec.glows.len(), MAX_DECORATION_GLOWS);
        assert_eq!(spec.borders[0].widths.max_width(), MAX_BORDER_WIDTH_PX);
        assert_eq!(spec.borders[0].opacity, 1.0);
        assert_eq!(spec.shadows[0].blur, MAX_BLUR_PX);
        assert_eq!(spec.shadows[0].x, -MAX_OFFSET_PX);
        assert_eq!(spec.shadows[0].spread, MAX_SPREAD_PX);
        assert_eq!(spec.glows[0].blur, 0.0);
        assert_eq!(spec.radius.kind, RadiusKind::Fixed([0.0; 4]));
        assert_eq!(spec.transition.damping, Some(1.0));
    }

    #[test]
    fn context_fingerprint_changes_on_state_mutations() {
        let base = WindowDecorationContext::default();
        let mut focused = base.clone();
        focused.focused = true;
        let mut titled = base.clone();
        titled.title = "Terminal";
        assert_ne!(base.state_fingerprint(), focused.state_fingerprint());
        assert_ne!(base.state_fingerprint(), titled.state_fingerprint());
    }
}
