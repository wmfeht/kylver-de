//! Pure-Rust declarative UI intermediate representation ([`ViewNode`]) lowered from Luau `ui.*`
//! constructors.

use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::{Deserialize, Serialize};

use crate::error::LuauError;

/// Maximum allowed nesting depth when lowering a Luau table into a [`ViewNode`] tree.
///
/// Prevents cyclic or maliciously deep Luau tables from overflowing the host stack.
pub const MAX_VIEW_NODE_DEPTH: usize = 64;

/// Maximum total number of [`ViewNode`] instances allowed in a single lowered tree.
///
/// Prevents exponential DAG fan-out tables from exhausting host memory.
pub const MAX_VIEW_NODES: usize = 16_384;

/// Declarative action reference attached to interactive [`ViewNode`] events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionRef {
    /// Action handler identifier passed to the extension's `on_action(state, action_id, payload)`.
    pub handler: String,
    /// Optional structured payload forwarded alongside the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl ActionRef {
    /// Creates an [`ActionRef`] with no payload.
    #[must_use]
    pub fn new(handler: impl Into<String>) -> Self {
        Self {
            handler: handler.into(),
            payload: None,
        }
    }

    /// Creates an [`ActionRef`] with a JSON payload.
    #[must_use]
    pub fn with_payload(handler: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            handler: handler.into(),
            payload: Some(payload),
        }
    }
}

/// Interactive event bindings and metadata shared across [`ViewNode`] variants.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionBinding {
    /// Optional stable reconciliation key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional tooltip string displayed on pointer hover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// Marks this node's layout bounds as an interactive hit region (for `OverlayInputMode::Regions`).
    #[serde(default)]
    pub hit_region: bool,
    /// Primary pointer press/click handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_press: Option<ActionRef>,
    /// Secondary (right-button) pointer press handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_secondary_press: Option<ActionRef>,
    /// Middle-button pointer press handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_middle_press: Option<ActionRef>,
    /// Double-click handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_double_press: Option<ActionRef>,
    /// Scroll wheel handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_wheel: Option<ActionRef>,
    /// Pointer hover state transition handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_hover_change: Option<ActionRef>,
    /// Pointer drag handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_drag: Option<ActionRef>,
    /// Key press handler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_key: Option<ActionRef>,
}

/// Four-sided padding or margin in logical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeInsets {
    /// Top inset in logical pixels.
    pub top: f32,
    /// Right inset in logical pixels.
    pub right: f32,
    /// Bottom inset in logical pixels.
    pub bottom: f32,
    /// Left inset in logical pixels.
    pub left: f32,
}

impl EdgeInsets {
    /// Uniform insets on all four sides.
    #[must_use]
    pub const fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Symmetric vertical/horizontal insets.
    #[must_use]
    pub const fn symmetric(vertical: f32, horizontal: f32) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }
}

/// Cross-axis alignment for layout containers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    /// Align children at the start edge.
    #[default]
    Start,
    /// Center children along the cross axis.
    Center,
    /// Align children at the end edge.
    End,
    /// Stretch children across the cross axis.
    Stretch,
}

/// Main-axis distribution for layout containers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Justify {
    /// Pack children toward the start edge.
    #[default]
    Start,
    /// Center children along the main axis.
    Center,
    /// Pack children toward the end edge.
    End,
    /// Distribute remaining space evenly between children.
    SpaceBetween,
    /// Distribute remaining space evenly around each child.
    SpaceAround,
    /// Distribute remaining space evenly between and around children.
    SpaceEvenly,
}

/// Scroll direction for [`ViewNode::Scroll`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollAxis {
    /// Scroll along the vertical axis only.
    #[default]
    Vertical,
    /// Scroll along the horizontal axis only.
    Horizontal,
    /// Scroll along both vertical and horizontal axes.
    Both,
}

/// Font weight hint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontWeight {
    /// Thin (100) weight.
    Thin,
    /// Light (300) weight.
    Light,
    /// Normal / Regular (400) weight.
    #[default]
    Normal,
    /// Medium (500) weight.
    Medium,
    /// Semi-bold (600) weight.
    SemiBold,
    /// Bold (700) weight.
    Bold,
    /// Extra-bold (800) weight.
    ExtraBold,
}

/// Horizontal text alignment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextAlign {
    /// Align text to the leading/left edge.
    #[default]
    Left,
    /// Center text horizontally.
    Center,
    /// Align text to the trailing/right edge.
    Right,
}

/// Image scaling fit mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageFit {
    /// Scale preserving aspect ratio so the entire image fits inside bounds.
    #[default]
    Contain,
    /// Scale preserving aspect ratio so the image covers the bounds (cropping excess).
    Cover,
    /// Stretch non-uniformly to fill the bounds.
    Fill,
    /// Render at intrinsic pixel dimensions without scaling.
    None,
}

/// Focal anchor alignment for cropped [`ViewNode::Image`] rendering (e.g. [`ImageFit::Cover`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageAnchor {
    /// Centered focal point `(0.5, 0.5)`.
    #[default]
    Center,
    /// Top-center focal point `(0.5, 0.0)`.
    Top,
    /// Bottom-center focal point `(0.5, 1.0)`.
    Bottom,
    /// Middle-left focal point `(0.0, 0.5)`.
    Left,
    /// Middle-right focal point `(1.0, 0.5)`.
    Right,
    /// Top-left corner `(0.0, 0.0)`.
    #[serde(alias = "top_left")]
    TopLeft,
    /// Top-right corner `(1.0, 0.0)`.
    #[serde(alias = "top_right")]
    TopRight,
    /// Bottom-left corner `(0.0, 1.0)`.
    #[serde(alias = "bottom_left")]
    BottomLeft,
    /// Bottom-right corner `(1.0, 1.0)`.
    #[serde(alias = "bottom_right")]
    BottomRight,
}

impl ImageAnchor {
    /// Returns normalized `(x, y)` anchor coordinates in `[0.0, 1.0]`.
    #[must_use]
    pub const fn as_factors(self) -> (f32, f32) {
        match self {
            Self::Center => (0.5, 0.5),
            Self::Top => (0.5, 0.0),
            Self::Bottom => (0.5, 1.0),
            Self::Left => (0.0, 0.5),
            Self::Right => (1.0, 0.5),
            Self::TopLeft => (0.0, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

/// Declarative spring animation specification lowered to Rune's native analytic spring engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SpringSpec {
    /// Named Rune spring preset (`"instant"`, `"snap"`, `"settle"`, `"reflow"`, `"glide"`,
    /// `"morph"`, `"pop"`, `"drift"`, or `"none"`).
    Preset(String),
    /// Custom spring parameters (`duration >= 0.0`, `bounce` clamped to `-1.0..=1.0`).
    Custom {
        /// Perceptual spring duration in seconds.
        duration: f32,
        /// Bounce factor in `[-1.0, 1.0]` (`0.0` = critically damped).
        #[serde(default)]
        bounce: f32,
    },
}

/// Declarative enter/exit transition specification lowered to Rune transitions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitionSpec {
    /// Starting/ending opacity during transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    /// Starting/ending uniform scale factor during transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    /// Horizontal offset in logical pixels during transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_x: Option<f32>,
    /// Vertical offset in logical pixels during transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_y: Option<f32>,
    /// Blur radius in logical pixels during transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<f32>,
    /// Optional spring used when entering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enter_spring: Option<SpringSpec>,
    /// Optional spring used when exiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_spring: Option<SpringSpec>,
    /// Skip enter animation on initial mount when `true`.
    #[serde(default)]
    pub enter_in_instant: bool,
}

fn default_loop_opacity_low() -> f32 {
    0.5
}

fn default_loop_opacity_high() -> f32 {
    1.0
}

/// Declarative periodic opacity loop lowered to Rune opacity cycling.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LoopOpacitySpec {
    /// Full cycle period in seconds (clamped to `[0.1, 3600.0]`).
    pub period: f32,
    /// Minimum opacity in `[0.0, 1.0]`.
    #[serde(default = "default_loop_opacity_low")]
    pub low: f32,
    /// Maximum opacity in `[0.0, 1.0]`.
    #[serde(default = "default_loop_opacity_high")]
    pub high: f32,
    /// Optional animation frame-rate cap in `[1.0, 60.0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
}

/// Declarative periodic rotation loop lowered to Rune rotation cycling.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LoopRotateSpec {
    /// Full 360-degree rotation period in seconds (clamped to `[0.1, 3600.0]`).
    pub period: f32,
    /// Optional animation frame-rate cap in `[1.0, 60.0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
}

/// Built-in keyframe sequence preset lowered to Rune keyframe sequences.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffectSequencePreset {
    /// No active effect sequence.
    #[default]
    None,
    /// Horizontal error/attention shake.
    Shake,
    /// Subtle multi-axis jitter.
    Jitter,
    /// Quick pop-up emphasis bounce.
    PopUp,
}

/// Declarative keyframe sequence lowered to Rune keyframe sequences.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectSequenceSpec {
    /// Built-in preset animation shape.
    pub preset: EffectSequencePreset,
    /// Optional displacement amplitude in logical pixels (clamped to `[0.0, 32.0]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amplitude: Option<f32>,
    /// Optional monotonic trigger counter used to replay one-shot sequences in-place on the
    /// same keyed node without changing any ancestor key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<u32>,
}

/// Declarative box shadow specification lowered to Rune box shadows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxShadowSpec {
    /// Horizontal offset in logical pixels.
    #[serde(default)]
    pub x: f32,
    /// Vertical offset in logical pixels.
    #[serde(default)]
    pub y: f32,
    /// Blur radius in logical pixels.
    #[serde(default)]
    pub blur: f32,
    /// Spread radius in logical pixels.
    #[serde(default)]
    pub spread: f32,
    /// Shadow color token or `#rrggbb[aa]` hex string.
    pub color: String,
    /// Renders an inset shadow when `true`.
    #[serde(default)]
    pub inset: bool,
}

/// Single color stop inside a [`LinearGradientSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearGradientStop {
    /// Normalized stop position in `[0.0, 1.0]`.
    pub pos: f32,
    /// Stop color token or `#rrggbb[aa]` hex string.
    pub color: String,
}

/// Declarative linear gradient specification lowered to Rune gradients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearGradientSpec {
    /// Gradient angle in degrees.
    #[serde(default)]
    pub angle_deg: f32,
    /// Ordered list of color stops.
    pub stops: Vec<LinearGradientStop>,
}

/// Host surface effects preset role lowered to Kylver's resolved surface shadow/glow tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceEffectsRole {
    /// No preset surface effect.
    #[default]
    None,
    /// Elevated popup/panel surface effect.
    Panel,
    /// Card-level container surface effect.
    Card,
}

/// Optical slot sizing for [`ViewNode::BarIconButton`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarSlotKind {
    /// Standard 27px icon slot.
    #[default]
    Icon,
    /// Compact 21px status indicator slot.
    Status,
}

/// Visual button emphasis variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ButtonVariant {
    /// Standard neutral button.
    #[default]
    Default,
    /// High-emphasis accent/primary button.
    Primary,
    /// Borderless transparent hover button.
    Ghost,
    /// Destructive/danger action button.
    Danger,
    /// Compact rounded pill button.
    Pill,
}

/// Icon content source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum IconSource {
    /// Unicode glyph rendered with a font (e.g. Nerd Font glyph).
    Glyph(String),
    /// Raw SVG markup or asset path.
    Svg(String),
    /// Named icon token (e.g. Lucide icon name).
    Named(String),
}

/// Styling properties applicable to any [`ViewNode`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStyle {
    /// Explicit width in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    /// Explicit height in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    /// Minimum width constraint in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<f32>,
    /// Maximum width constraint in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<f32>,
    /// Minimum height constraint in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<f32>,
    /// Maximum height constraint in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<f32>,
    /// Flex grow weight inside a flex container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flex: Option<f32>,
    /// Inner padding insets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<EdgeInsets>,
    /// Outer margin insets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<EdgeInsets>,
    /// Spacing between children in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<f32>,
    /// Cross-axis alignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
    /// Main-axis justification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justify: Option<Justify>,
    /// Clips overflowing descendants to this node's bounds when `true`.
    #[serde(default)]
    pub clip: bool,
    /// Node opacity multiplier in `[0.0, 1.0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    /// Theme color token (e.g. `"bar.bg"`, `"popup.bg"`, `"accent"`) or `#rrggbb[aa]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    /// Border stroke color token or hex string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<String>,
    /// Border width in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f32>,
    /// Corner radius in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f32>,
    /// Foreground / text color token or hex string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Font family override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    /// Font size in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f32>,
    /// Font weight override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<FontWeight>,
    /// Italic text style when `true`.
    #[serde(default)]
    pub italic: bool,
    /// Enables line wrapping when `true`.
    #[serde(default)]
    pub wrap: bool,
    /// Ellipsizes overflowing single-line text when `true`.
    #[serde(default)]
    pub ellipsize: bool,
    /// Explicit z-order layer offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_index: Option<i32>,
    /// Absolute X offset inside a `Stack` container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    /// Absolute Y offset inside a `Stack` container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    /// Visual X translation transform in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_x: Option<f32>,
    /// Visual Y translation transform in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_y: Option<f32>,
    /// Uniform visual scale transform factor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    /// Rotation angle in degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate_deg: Option<f32>,
    /// Normalized transform origin `[x, y]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<[f32; 2]>,
    /// Scale multiplier applied while pressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub press_scale: Option<f32>,
    /// Analytic spring applied to layout/transform changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion: Option<SpringSpec>,
    /// Enter/exit transition specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionSpec>,
    /// Shared-element matched geometry identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_id: Option<String>,
    /// Animates matched geometry in place when `true`.
    #[serde(default)]
    pub matched_in_place: bool,
    /// Delay before enter animation starts (in seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enter_delay: Option<f32>,
    /// Continuous opacity pulse loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_opacity: Option<LoopOpacitySpec>,
    /// Continuous rotation loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_rotate: Option<LoopRotateSpec>,
    /// Triggerable one-shot effect sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_sequence: Option<EffectSequenceSpec>,
    /// Edge fade widths `[left, top, right, bottom]` when clipping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_fade: Option<[f32; 4]>,
    /// Backdrop frosted-glass blur radius in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_blur: Option<f32>,
    /// Background linear gradient specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient: Option<LinearGradientSpec>,
    /// Box shadows drawn around the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Vec<BoxShadowSpec>>,
    /// Theme-resolved surface elevation preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_effects: Option<SurfaceEffectsRole>,
    /// Background color override while pointer hovers the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_bg: Option<String>,
    /// Border color override while pointer hovers the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_border: Option<String>,
    /// Raises the node visually above siblings when `true`.
    #[serde(default)]
    pub raise: bool,
    /// Hints that the renderer may cache the subtree layer when `true`.
    #[serde(default)]
    pub cache: bool,
}

/// Common style and event bindings carried by every [`ViewNode`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeProps {
    /// Visual and layout styling properties.
    #[serde(default)]
    pub style: NodeStyle,
    /// Interactive event handlers and reconciliation key.
    #[serde(default)]
    pub events: ActionBinding,
}

/// Option entry for [`ViewNode::Dropdown`] and [`ViewNode::Segmented`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceOption {
    /// Wire value passed back to `on_change`.
    pub value: String,
    /// Human-readable option label.
    pub label: String,
    /// Optional leading icon glyph or name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Disables selecting this option when `true`.
    #[serde(default)]
    pub disabled: bool,
}

/// Tick mark rendered along a [`ViewNode::Slider`] track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliderTick {
    /// Numeric value along the slider range where the tick is placed.
    pub value: f64,
    /// Optional label rendered beneath the tick mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// 2D point for vector canvas primitives.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CanvasPoint {
    /// Horizontal coordinate in canvas logical pixels.
    pub x: f32,
    /// Vertical coordinate in canvas logical pixels.
    pub y: f32,
}

/// 2D drawing operations for [`ViewNode::Canvas`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CanvasOp {
    /// Axis-aligned rectangle (optionally rounded).
    Rect {
        /// Left coordinate.
        x: f32,
        /// Top coordinate.
        y: f32,
        /// Width in logical pixels.
        width: f32,
        /// Height in logical pixels.
        height: f32,
        /// Optional fill color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        /// Optional stroke color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        /// Optional stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        /// Optional corner radius in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f32>,
    },
    /// Circle centered at `(cx, cy)`.
    Circle {
        /// Center X coordinate.
        cx: f32,
        /// Center Y coordinate.
        cy: f32,
        /// Circle radius in logical pixels.
        radius: f32,
        /// Optional fill color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        /// Optional stroke color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        /// Optional stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    /// Circular arc centered at `(cx, cy)`.
    Arc {
        /// Center X coordinate.
        cx: f32,
        /// Center Y coordinate.
        cy: f32,
        /// Arc radius in logical pixels.
        radius: f32,
        /// Starting angle in radians.
        start_angle: f32,
        /// Ending angle in radians.
        end_angle: f32,
        /// Optional fill color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        /// Optional stroke color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        /// Optional stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    /// Straight line segment from `(x1, y1)` to `(x2, y2)`.
    Line {
        /// Start X coordinate.
        x1: f32,
        /// Start Y coordinate.
        y1: f32,
        /// End X coordinate.
        x2: f32,
        /// End Y coordinate.
        y2: f32,
        /// Stroke color token or hex string.
        stroke: String,
        /// Optional stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    /// Connected sequence of line segments.
    Polyline {
        /// Ordered vertex list.
        points: Vec<CanvasPoint>,
        /// Stroke color token or hex string.
        stroke: String,
        /// Optional stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        /// Connects the last vertex back to the first when `true`.
        #[serde(default)]
        closed: bool,
    },
    /// Filled and/or stroked polygon.
    Polygon {
        /// Ordered polygon vertices.
        points: Vec<CanvasPoint>,
        /// Optional fill color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        /// Optional stroke color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        /// Optional stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    /// Text string drawn at `(x, y)`.
    Text {
        /// Anchor X coordinate.
        x: f32,
        /// Anchor Y coordinate.
        y: f32,
        /// UTF-8 text content.
        text: String,
        /// Optional text color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        /// Optional font size in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_size: Option<f32>,
        /// Optional font family name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        /// Horizontal text alignment relative to `x`.
        #[serde(default)]
        align: TextAlign,
    },
    /// Raw RGBA8 pixel buffer blitted at `(x, y)`.
    Pixels {
        /// Left destination coordinate.
        x: f32,
        /// Top destination coordinate.
        y: f32,
        /// Source bitmap width in pixels.
        width: u32,
        /// Source bitmap height in pixels.
        height: u32,
        /// Optional destination draw width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draw_width: Option<f32>,
        /// Optional destination draw height in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draw_height: Option<f32>,
        /// Raw RGBA8 pixel data (`width * height * 4` bytes).
        rgba: Vec<u8>,
    },
}

/// Pure-Rust declarative UI intermediate representation lowered from Luau `ui.*` constructors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum ViewNode {
    // --- Layout ---
    /// Horizontal flex row container.
    Row {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Ordered child nodes.
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    /// Vertical flex column container.
    Col {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Ordered child nodes.
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    /// Overlapping Z-stack container.
    Stack {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Ordered child nodes (later entries draw on top).
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    /// Flexible empty spacer consuming available main-axis space.
    Spacer {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Flex grow weight (defaults to `1.0`).
        #[serde(default = "default_flex")]
        flex: f32,
    },
    /// Scrollable viewport container.
    Scroll {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Enabled scroll axes.
        #[serde(default)]
        axis: ScrollAxis,
        /// Ordered child nodes.
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    /// Fixed-column grid container.
    Grid {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Number of columns (`>= 1`).
        columns: u32,
        /// Optional gap between rows in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row_gap: Option<f32>,
        /// Optional gap between columns in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        col_gap: Option<f32>,
        /// Ordered grid items.
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    /// Generic box container.
    Box {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Ordered child nodes.
        #[serde(default)]
        children: Vec<ViewNode>,
    },

    // --- Bar & Display ---
    /// Status bar optical icon/status button.
    BarIconButton {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Optional Nerd Font / Unicode glyph.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glyph: Option<String>,
        /// Optional inline SVG markup or icon identifier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        svg: Option<String>,
        /// Optional font family override for `glyph`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        /// Optical slot size class.
        #[serde(default)]
        slot: BarSlotKind,
        /// Active/highlighted state (e.g. open popup or active workspace).
        #[serde(default)]
        active: bool,
        /// Optional opacity override.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opacity: Option<f32>,
        /// Optional foreground color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        /// Optional short text label rendered alongside the icon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Styled text leaf node.
    Text {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// UTF-8 text content.
        text: String,
        /// Horizontal text alignment.
        #[serde(default)]
        align: TextAlign,
    },
    /// Vector or glyph icon node.
    Icon {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Icon content source.
        source: IconSource,
        /// Optional icon size in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f32>,
        /// Optional font family override for glyph icons.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        /// Optional tint/foreground color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    /// Horizontally scrolling marquee text label.
    Marquee {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// UTF-8 text content.
        text: String,
        /// Optional visible viewport width before scrolling activates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<f32>,
        /// Scroll velocity in logical pixels per second.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_px_per_sec: Option<f32>,
        /// Pauses marquee motion when `true`.
        #[serde(default)]
        paused: bool,
        /// Gap between repeated marquee copies in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<f32>,
    },
    /// Raster or SVG image node.
    Image {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// File path, icon name, or cached media URI.
        source: String,
        /// Optional display width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f32>,
        /// Optional display height in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f32>,
        /// Tints monochrome symbolic icons with the current text color when `true`.
        #[serde(default)]
        symbolic_tint: bool,
        /// Image scaling fit mode.
        #[serde(default)]
        fit: ImageFit,
        /// Optional decode target width for downscaled thumbnail pools.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decode_width: Option<f32>,
        /// Optional decode target height for downscaled thumbnail pools.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decode_height: Option<f32>,
        /// Optional placeholder background color token while loading.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder_bg: Option<String>,
        /// Optional focal anchor for cropped fit modes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor: Option<ImageAnchor>,
    },
    /// Small circular status dot.
    Dot {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Circle diameter in logical pixels.
        diameter: f32,
        /// Optional fill color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        /// Optional border stroke color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_color: Option<String>,
        /// Optional border stroke width in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_width: Option<f32>,
    },

    // --- Panel Controls ---
    /// Interactive button control.
    Button {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Button caption text.
        label: String,
        /// Optional leading icon glyph or name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        /// Visual emphasis variant.
        #[serde(default)]
        variant: ButtonVariant,
        /// Disables pointer and keyboard interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Active/toggled visual state.
        #[serde(default)]
        active: bool,
    },
    /// Labeled boolean toggle switch control.
    Toggle {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Primary switch label.
        label: String,
        /// Optional secondary description text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Current boolean switch value.
        checked: bool,
        /// Disables interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Action invoked when the switch state changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    /// Continuous or stepped numeric slider control.
    Slider {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Optional caption label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Minimum numeric value.
        min: f64,
        /// Maximum numeric value (`>= min`).
        max: f64,
        /// Optional step increment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        /// Current numeric value.
        value: f64,
        /// Optional display unit suffix (e.g. `"%"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        /// Optional tick marks along the slider track.
        #[serde(default)]
        ticks: Vec<SliderTick>,
        /// Disables interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Action invoked continuously while scrubbing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        /// Action invoked once scrubbing commits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_commit: Option<ActionRef>,
    },
    /// Single-select dropdown picker control.
    Dropdown {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Optional field caption.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Currently selected option value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        /// Available options.
        options: Vec<ChoiceOption>,
        /// Placeholder shown when no option is selected.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        /// Disables interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Action invoked when selection changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    /// Inline segmented choice control.
    Segmented {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Currently selected segment value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        /// Segment options.
        options: Vec<ChoiceOption>,
        /// Disables interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Action invoked when selection changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    /// Single-line text input field.
    TextField {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Current text value.
        value: String,
        /// Optional placeholder shown when empty.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        /// Masks characters as dots when `true`.
        #[serde(default)]
        secret: bool,
        /// Requests focus automatically on mount when `true`.
        #[serde(default)]
        autofocus: bool,
        /// Disables editing when `true`.
        #[serde(default)]
        disabled: bool,
        /// Action invoked as text changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        /// Action invoked when the user presses Enter/Return.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_submit: Option<ActionRef>,
    },
    /// Numeric stepper / input field.
    NumberField {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Optional field caption.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Current numeric value.
        value: f64,
        /// Optional minimum bound.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        /// Optional maximum bound.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        /// Optional step increment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        /// Optional unit suffix.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        /// Disables interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Action invoked as the value changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        /// Action invoked when the edit commits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_commit: Option<ActionRef>,
    },
    /// Horizontal progress / level bar.
    Progress {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Fill fraction clamped to `[0.0, 1.0]`.
        fraction: f32,
        /// Optional secondary reference tick in `[0.0, 1.0]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tick: Option<f32>,
        /// Enables an indeterminate pulsing highlight when `true`.
        #[serde(default)]
        pulsing: bool,
        /// Optional bar thickness in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f32>,
        /// Optional active fill color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        /// Optional background track color token or hex string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track_color: Option<String>,
    },
    /// Standard panel header banner with icon, title, subtitle, and optional trailing control.
    PanelHero {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Optional leading icon glyph or name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        /// Optional font family override for `icon`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_font_family: Option<String>,
        /// Optional icon size in logical pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_size: Option<f32>,
        /// Primary banner title.
        title: String,
        /// Optional secondary subtitle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        /// Optional trailing child node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<Box<ViewNode>>,
    },
    /// Section divider heading with optional trailing action node.
    SectionHeader {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Section title text.
        title: String,
        /// Optional trailing child node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<Box<ViewNode>>,
    },
    /// Hairline horizontal or vertical separator rule.
    Separator {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Renders a vertical rule when `true` (horizontal by default).
        #[serde(default)]
        vertical: bool,
    },
    /// Selectable list / menu row item.
    MenuRow {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Primary row label.
        label: String,
        /// Optional secondary subtitle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        /// Optional leading icon glyph or name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        /// Optional trailing badge or shortcut text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing_text: Option<String>,
        /// Renders a checkmark indicator when `true`.
        #[serde(default)]
        checked: bool,
        /// Renders a submenu chevron indicator when `true`.
        #[serde(default)]
        has_submenu: bool,
        /// Disables row interaction when `true`.
        #[serde(default)]
        disabled: bool,
        /// Applies destructive/danger styling when `true`.
        #[serde(default)]
        danger: bool,
    },

    // --- 2D Vector Canvas ---
    /// Retained 2D vector and pixel drawing canvas.
    Canvas {
        /// Style and event bindings.
        #[serde(default)]
        props: NodeProps,
        /// Canvas width in logical pixels.
        width: f32,
        /// Canvas height in logical pixels.
        height: f32,
        /// Ordered drawing operations.
        #[serde(default)]
        ops: Vec<CanvasOp>,
    },
}

const fn default_flex() -> f32 {
    1.0
}

impl ViewNode {
    /// Builds an isolated urgent error badge rendered when an extension throws a runtime error.
    #[must_use]
    pub fn error_badge(extension_id: &str, message: &str) -> Self {
        Self::BarIconButton {
            props: NodeProps {
                style: NodeStyle {
                    color: Some("urgent".to_owned()),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some(format!("error:{extension_id}")),
                    tooltip: Some(format!("Extension '{extension_id}' error: {message}")),
                    ..ActionBinding::default()
                },
            },
            glyph: Some("\u{f071}".to_owned()),
            svg: None,
            font_family: None,
            slot: BarSlotKind::Status,
            active: true,
            opacity: Some(1.0),
            color: Some("urgent".to_owned()),
            label: None,
        }
    }

    /// Lowers an optional Luau return value (`nil` -> `Ok(None)`, table -> `Ok(Some(ViewNode))`).
    ///
    /// # Errors
    /// Returns [`LuauError::ViewNodeLowering`] if the returned table violates the `ViewNode`
    /// schema.
    pub fn from_lua_optional(lua: &Lua, value: Value) -> Result<Option<Self>, LuauError> {
        match value {
            Value::Nil => Ok(None),
            other => Self::from_lua_value(lua, other).map(Some),
        }
    }

    /// Lowers a Luau value produced by `ui.*` (or a plain declarative table) into a [`ViewNode`].
    ///
    /// Enforces [`MAX_VIEW_NODE_DEPTH`] and [`MAX_VIEW_NODES`] using an explicit heap work stack
    /// so cyclic, over-deep, or exponentially fanning Luau tables cannot stack-overflow or
    /// exhaust host memory.
    ///
    /// # Errors
    /// Returns [`LuauError::ViewNodeLowering`] if the value is not a valid `ViewNode` table or
    /// exceeds depth/node limits.
    pub fn from_lua_value(lua: &Lua, value: Value) -> Result<Self, LuauError> {
        lower_node_tree(lua, value, "root")
    }
}

/// Registers the ergonomic `ui` table of declarative node constructors in a Luau VM.
///
/// # Errors
/// Returns an [`mlua::Error`] if creating Luau tables or functions fails.
pub fn register_ui_module(lua: &Lua) -> mlua::Result<Table> {
    let ui = lua.create_table()?;

    // Container constructors supporting (props?, children?) or ({ child1, child2, ... })
    for (name, kind) in [
        ("row", "row"),
        ("col", "col"),
        ("stack", "stack"),
        ("scroll", "scroll"),
        ("grid", "grid"),
        ("box", "box"),
    ] {
        let kind_str = kind.to_owned();
        let f = lua.create_function(
            move |lua, (first, second): (Option<Value>, Option<Value>)| {
                build_container_table(lua, &kind_str, first, second)
            },
        )?;
        ui.set(name, f)?;
    }

    // Spacer: ui.spacer() | ui.spacer(flex) | ui.spacer({ flex = ... })
    ui.set(
        "spacer",
        lua.create_function(|lua, arg: Option<Value>| {
            let t = match arg {
                None | Some(Value::Nil) => lua.create_table()?,
                Some(Value::Number(n)) => {
                    let t = lua.create_table()?;
                    t.set("flex", n)?;
                    t
                }
                Some(Value::Integer(n)) => {
                    let t = lua.create_table()?;
                    t.set("flex", n as f64)?;
                    t
                }
                Some(Value::Table(t)) => clone_shallow(lua, &t)?,
                Some(other) => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "ui.spacer expects number or table, got {}",
                        other.type_name()
                    )));
                }
            };
            t.set("__node", "spacer")?;
            Ok(t)
        })?,
    )?;

    // Text: ui.text("hi") | ui.text("hi", { color = "accent" }) | ui.text({ text = "hi" })
    ui.set(
        "text",
        lua.create_function(|lua, (first, second): (Value, Option<Table>)| {
            let t = match first {
                Value::String(s) => {
                    let t = match second {
                        Some(props) => clone_shallow(lua, &props)?,
                        None => lua.create_table()?,
                    };
                    t.set("text", s)?;
                    t
                }
                Value::Table(props) => clone_shallow(lua, &props)?,
                other => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "ui.text expects string or table, got {}",
                        other.type_name()
                    )));
                }
            };
            t.set("__node", "text")?;
            Ok(t)
        })?,
    )?;

    // Separator: ui.separator() | ui.separator({ vertical = true })
    ui.set(
        "separator",
        lua.create_function(|lua, arg: Option<Table>| {
            let t = match arg {
                Some(props) => clone_shallow(lua, &props)?,
                None => lua.create_table()?,
            };
            t.set("__node", "separator")?;
            Ok(t)
        })?,
    )?;

    // Standard single-table constructors
    for (name, kind) in [
        ("bar_icon_button", "bar_icon_button"),
        ("icon", "icon"),
        ("marquee", "marquee"),
        ("image", "image"),
        ("dot", "dot"),
        ("button", "button"),
        ("toggle", "toggle"),
        ("slider", "slider"),
        ("dropdown", "dropdown"),
        ("segmented", "segmented"),
        ("text_field", "text_field"),
        ("number_field", "number_field"),
        ("progress", "progress"),
        ("panel_hero", "panel_hero"),
        ("section_header", "section_header"),
        ("menu_row", "menu_row"),
        ("canvas", "canvas"),
    ] {
        let kind_str = kind.to_owned();
        let f = lua.create_function(move |lua, props: Option<Table>| {
            let t = match props {
                Some(p) => clone_shallow(lua, &p)?,
                None => lua.create_table()?,
            };
            t.set("__node", kind_str.as_str())?;
            Ok(t)
        })?;
        ui.set(name, f)?;
    }

    // Helper: ui.action(handler, payload?) -> { handler = ..., payload = ... }
    ui.set(
        "action",
        lua.create_function(|lua, (handler, payload): (String, Option<Value>)| {
            let t = lua.create_table()?;
            t.set("handler", handler)?;
            if let Some(p) = payload {
                t.set("payload", p)?;
            }
            Ok(t)
        })?,
    )?;

    // Helper namespace: ui.draw.{rect, circle, arc, line, polyline, polygon, text, pixels}
    let draw = lua.create_table()?;
    for op_name in [
        "rect", "circle", "arc", "line", "polyline", "polygon", "text", "pixels",
    ] {
        let op_owned = op_name.to_owned();
        let f = lua.create_function(move |lua, props: Table| {
            let t = clone_shallow(lua, &props)?;
            t.set("op", op_owned.as_str())?;
            Ok(t)
        })?;
        draw.set(op_name, f)?;
    }
    ui.set("draw", draw)?;

    Ok(ui)
}

fn clone_shallow(lua: &Lua, src: &Table) -> mlua::Result<Table> {
    let dst = lua.create_table()?;
    for pair in src.pairs::<Value, Value>() {
        let (k, v) = pair?;
        dst.set(k, v)?;
    }
    Ok(dst)
}

fn build_container_table(
    lua: &Lua,
    kind: &str,
    first: Option<Value>,
    second: Option<Value>,
) -> mlua::Result<Table> {
    let table = match first {
        None | Some(Value::Nil) => lua.create_table()?,
        Some(Value::Table(t)) => clone_shallow(lua, &t)?,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "ui.{kind} expects a table, got {}",
                other.type_name()
            )));
        }
    };

    if let Some(Value::Table(children)) = second {
        table.set("children", children)?;
    } else if let Some(other) = second
        && !matches!(other, Value::Nil)
    {
        return Err(mlua::Error::RuntimeError(format!(
            "ui.{kind} second argument (children) must be a table, got {}",
            other.type_name()
        )));
    }

    table.set("__node", kind)?;
    Ok(table)
}

// ============================================================================
// Luau -> Rust ViewNode Lowering
// ============================================================================

fn err(path: &str, message: impl Into<String>) -> LuauError {
    LuauError::ViewNodeLowering {
        path: path.to_owned(),
        message: message.into(),
    }
}

struct LoweringBudget {
    remaining_nodes: usize,
}

impl LoweringBudget {
    fn take_node(&mut self, path: &str) -> Result<(), LuauError> {
        if self.remaining_nodes == 0 {
            return Err(err(
                path,
                format!("ViewNode tree exceeds maximum node count ({MAX_VIEW_NODES})"),
            ));
        }
        self.remaining_nodes -= 1;
        Ok(())
    }
}

enum PendingParent {
    Row {
        props: NodeProps,
        children: Vec<ViewNode>,
    },
    Col {
        props: NodeProps,
        children: Vec<ViewNode>,
    },
    Stack {
        props: NodeProps,
        children: Vec<ViewNode>,
    },
    Box {
        props: NodeProps,
        children: Vec<ViewNode>,
    },
    Scroll {
        props: NodeProps,
        axis: ScrollAxis,
        children: Vec<ViewNode>,
    },
    Grid {
        props: NodeProps,
        columns: u32,
        row_gap: Option<f32>,
        col_gap: Option<f32>,
        children: Vec<ViewNode>,
    },
    PanelHero {
        props: NodeProps,
        icon: Option<String>,
        icon_font_family: Option<String>,
        icon_size: Option<f32>,
        title: String,
        subtitle: Option<String>,
        trailing: Option<Box<ViewNode>>,
    },
    SectionHeader {
        props: NodeProps,
        title: String,
        trailing: Option<Box<ViewNode>>,
    },
}

impl PendingParent {
    fn push_child(&mut self, child: ViewNode) {
        match self {
            Self::Row { children, .. }
            | Self::Col { children, .. }
            | Self::Stack { children, .. }
            | Self::Box { children, .. }
            | Self::Scroll { children, .. }
            | Self::Grid { children, .. } => children.push(child),
            Self::PanelHero { trailing, .. } | Self::SectionHeader { trailing, .. } => {
                *trailing = Some(Box::new(child));
            }
        }
    }

    fn finish(self) -> ViewNode {
        match self {
            Self::Row { props, children } => ViewNode::Row { props, children },
            Self::Col { props, children } => ViewNode::Col { props, children },
            Self::Stack { props, children } => ViewNode::Stack { props, children },
            Self::Box { props, children } => ViewNode::Box { props, children },
            Self::Scroll {
                props,
                axis,
                children,
            } => ViewNode::Scroll {
                props,
                axis,
                children,
            },
            Self::Grid {
                props,
                columns,
                row_gap,
                col_gap,
                children,
            } => ViewNode::Grid {
                props,
                columns,
                row_gap,
                col_gap,
                children,
            },
            Self::PanelHero {
                props,
                icon,
                icon_font_family,
                icon_size,
                title,
                subtitle,
                trailing,
            } => ViewNode::PanelHero {
                props,
                icon,
                icon_font_family,
                icon_size,
                title,
                subtitle,
                trailing,
            },
            Self::SectionHeader {
                props,
                title,
                trailing,
            } => ViewNode::SectionHeader {
                props,
                title,
                trailing,
            },
        }
    }
}

struct LowerFrame {
    parent: PendingParent,
    /// Remaining child `(value, path)` pairs in reverse order so `.pop()` yields children in order.
    remaining_children: Vec<(Value, String)>,
}

enum LoweredStep {
    Leaf(ViewNode),
    Parent(LowerFrame),
}

/// Iteratively lowers a Luau `ViewNode` tree using an explicit heap stack so cyclic, deep, or
/// wide DAG tables never overflow the Rust call stack or exhaust memory.
fn lower_node_tree(lua: &Lua, root_value: Value, root_path: &str) -> Result<ViewNode, LuauError> {
    let mut budget = LoweringBudget {
        remaining_nodes: MAX_VIEW_NODES,
    };
    let mut stack: Vec<LowerFrame> = Vec::new();
    let mut current: Option<(Value, String)> = Some((root_value, root_path.to_owned()));

    loop {
        if let Some((value, path)) = current.take() {
            if stack.len() > MAX_VIEW_NODE_DEPTH {
                return Err(err(
                    &path,
                    format!("ViewNode tree exceeds maximum nesting depth ({MAX_VIEW_NODE_DEPTH})"),
                ));
            }
            budget.take_node(&path)?;

            match lower_single_step(lua, value, &path, &budget)? {
                LoweredStep::Parent(mut frame) => {
                    if let Some(next_child) = frame.remaining_children.pop() {
                        stack.push(frame);
                        current = Some(next_child);
                        continue;
                    }
                    let completed = frame.parent.finish();
                    if let Some(node) = attach_and_unwind(&mut stack, completed, &mut current) {
                        return Ok(node);
                    }
                }
                LoweredStep::Leaf(completed) => {
                    if let Some(node) = attach_and_unwind(&mut stack, completed, &mut current) {
                        return Ok(node);
                    }
                }
            }
        } else {
            return Err(err(root_path, "internal ViewNode lowering state error"));
        }
    }
}

fn attach_and_unwind(
    stack: &mut Vec<LowerFrame>,
    mut completed: ViewNode,
    next_work: &mut Option<(Value, String)>,
) -> Option<ViewNode> {
    loop {
        let Some(top) = stack.last_mut() else {
            return Some(completed);
        };
        top.parent.push_child(completed);
        if let Some(next_child) = top.remaining_children.pop() {
            *next_work = Some(next_child);
            return None;
        }
        let finished_frame = stack.pop()?;
        completed = finished_frame.parent.finish();
    }
}

fn lower_single_step(
    lua: &Lua,
    value: Value,
    path: &str,
    budget: &LoweringBudget,
) -> Result<LoweredStep, LuauError> {
    let table = match value {
        Value::Table(t) => t,
        other => {
            return Err(err(
                path,
                format!("expected a ViewNode table, got {}", other.type_name()),
            ));
        }
    };

    let kind: String = get_opt_string(&table, "__node", path)?
        .or(get_opt_string(&table, "node", path)?)
        .or(get_opt_string(&table, "type", path)?)
        .ok_or_else(|| {
            err(
                path,
                "missing node kind ('__node' / 'node' / 'type'); construct nodes via ui.*",
            )
        })?;

    let node_path = format!("{path}.{kind}");
    let props = lower_props(lua, &table, &node_path, kind.as_str())?;

    match kind.as_str() {
        "row" | "col" | "stack" | "box" => {
            let remaining_children =
                extract_child_values(&table, &node_path, budget.remaining_nodes)?;
            let parent = match kind.as_str() {
                "row" => PendingParent::Row {
                    props,
                    children: Vec::with_capacity(remaining_children.len()),
                },
                "col" => PendingParent::Col {
                    props,
                    children: Vec::with_capacity(remaining_children.len()),
                },
                "stack" => PendingParent::Stack {
                    props,
                    children: Vec::with_capacity(remaining_children.len()),
                },
                _ => PendingParent::Box {
                    props,
                    children: Vec::with_capacity(remaining_children.len()),
                },
            };
            Ok(LoweredStep::Parent(LowerFrame {
                parent,
                remaining_children,
            }))
        }
        "scroll" => {
            let axis = match get_opt_string(&table, "axis", &node_path)?.as_deref() {
                None | Some("vertical") => ScrollAxis::Vertical,
                Some("horizontal") => ScrollAxis::Horizontal,
                Some("both") => ScrollAxis::Both,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.axis"),
                        format!("invalid scroll axis '{other}'"),
                    ));
                }
            };
            let remaining_children =
                extract_child_values(&table, &node_path, budget.remaining_nodes)?;
            Ok(LoweredStep::Parent(LowerFrame {
                parent: PendingParent::Scroll {
                    props,
                    axis,
                    children: Vec::with_capacity(remaining_children.len()),
                },
                remaining_children,
            }))
        }
        "grid" => {
            let columns = get_opt_u32(&table, "columns", &node_path)?.unwrap_or(2);
            if columns == 0 {
                return Err(err(&format!("{node_path}.columns"), "columns must be >= 1"));
            }
            let remaining_children =
                extract_child_values(&table, &node_path, budget.remaining_nodes)?;
            Ok(LoweredStep::Parent(LowerFrame {
                parent: PendingParent::Grid {
                    props,
                    columns,
                    row_gap: get_opt_f32(&table, "row_gap", &node_path)?,
                    col_gap: get_opt_f32(&table, "col_gap", &node_path)?,
                    children: Vec::with_capacity(remaining_children.len()),
                },
                remaining_children,
            }))
        }
        "panel_hero" => {
            let remaining_children = extract_opt_child_value(&table, "trailing", &node_path)?;
            Ok(LoweredStep::Parent(LowerFrame {
                parent: PendingParent::PanelHero {
                    props,
                    icon: get_opt_string(&table, "icon", &node_path)?,
                    icon_font_family: get_opt_string(&table, "icon_font_family", &node_path)?,
                    icon_size: get_opt_f32(&table, "icon_size", &node_path)?,
                    title: get_req_string(&table, "title", &node_path)?,
                    subtitle: get_opt_string(&table, "subtitle", &node_path)?,
                    trailing: None,
                },
                remaining_children,
            }))
        }
        "section_header" => {
            let remaining_children = extract_opt_child_value(&table, "trailing", &node_path)?;
            Ok(LoweredStep::Parent(LowerFrame {
                parent: PendingParent::SectionHeader {
                    props,
                    title: get_req_string(&table, "title", &node_path)?,
                    trailing: None,
                },
                remaining_children,
            }))
        }
        _ => lower_leaf_node(lua, &table, kind.as_str(), props, path, &node_path)
            .map(LoweredStep::Leaf),
    }
}

fn lower_leaf_node(
    lua: &Lua,
    table: &Table,
    kind: &str,
    props: NodeProps,
    path: &str,
    node_path: &str,
) -> Result<ViewNode, LuauError> {
    match kind {
        "spacer" => Ok(ViewNode::Spacer {
            flex: get_opt_f32(table, "flex", node_path)?.unwrap_or(1.0),
            props,
        }),
        "bar_icon_button" => {
            let slot = match get_opt_string(table, "slot", node_path)?.as_deref() {
                None | Some("icon") => BarSlotKind::Icon,
                Some("status") => BarSlotKind::Status,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.slot"),
                        format!("invalid bar slot '{other}', expected 'icon' or 'status'"),
                    ));
                }
            };
            let opacity = get_opt_f32(table, "opacity", node_path)?;
            let color = get_opt_string(table, "color", node_path)?;
            Ok(ViewNode::BarIconButton {
                props,
                glyph: get_opt_string(table, "glyph", node_path)?,
                svg: get_opt_string(table, "svg", node_path)?,
                font_family: get_opt_string(table, "font_family", node_path)?,
                slot,
                active: get_opt_bool(table, "active", node_path)?.unwrap_or(false),
                opacity,
                color,
                label: get_opt_string(table, "label", node_path)?,
            })
        }
        "text" => {
            let text = get_req_string(table, "text", node_path)?;
            let align = parse_text_align(
                get_opt_string(table, "align", node_path)?.as_deref(),
                &format!("{node_path}.align"),
            )?;
            Ok(ViewNode::Text { props, text, align })
        }
        "icon" => {
            let source = if let Some(glyph) = get_opt_string(table, "glyph", node_path)? {
                IconSource::Glyph(glyph)
            } else if let Some(svg) = get_opt_string(table, "svg", node_path)? {
                IconSource::Svg(svg)
            } else if let Some(named) = get_opt_string(table, "name", node_path)? {
                IconSource::Named(named)
            } else {
                return Err(err(
                    node_path,
                    "icon requires one of 'glyph', 'svg', or 'name'",
                ));
            };
            Ok(ViewNode::Icon {
                props,
                source,
                size: get_opt_f32(table, "size", node_path)?,
                font_family: get_opt_string(table, "font_family", node_path)?,
                color: get_opt_string(table, "color", node_path)?,
            })
        }
        "marquee" => Ok(ViewNode::Marquee {
            props,
            text: get_req_string(table, "text", node_path)?,
            max_width: get_opt_f32(table, "max_width", node_path)?,
            speed_px_per_sec: get_opt_f32(table, "speed_px_per_sec", node_path)?,
            paused: get_opt_bool(table, "paused", node_path)?.unwrap_or(false),
            gap: get_opt_f32(table, "gap", node_path)?,
        }),
        "image" => {
            let fit = match get_opt_string(table, "fit", node_path)?.as_deref() {
                None | Some("contain") => ImageFit::Contain,
                Some("cover") => ImageFit::Cover,
                Some("fill") => ImageFit::Fill,
                Some("none") => ImageFit::None,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.fit"),
                        format!("invalid image fit '{other}'"),
                    ));
                }
            };
            Ok(ViewNode::Image {
                props,
                source: get_req_string(table, "source", node_path)?,
                width: get_opt_f32(table, "width", node_path)?,
                height: get_opt_f32(table, "height", node_path)?,
                symbolic_tint: get_opt_bool(table, "symbolic_tint", node_path)?.unwrap_or(false),
                fit,
                decode_width: get_opt_pos_f32(table, "decode_width", node_path)?,
                decode_height: get_opt_pos_f32(table, "decode_height", node_path)?,
                placeholder_bg: get_opt_string(table, "placeholder_bg", node_path)?,
                anchor: lower_opt_image_anchor(table, "anchor", node_path)?,
            })
        }
        "dot" => Ok(ViewNode::Dot {
            props,
            diameter: get_opt_f32(table, "diameter", node_path)?.unwrap_or(10.0),
            fill: get_opt_string(table, "fill", node_path)?,
            border_color: get_opt_string(table, "border_color", node_path)?,
            border_width: get_opt_f32(table, "border_width", node_path)?,
        }),
        "button" => {
            let variant = match get_opt_string(table, "variant", node_path)?.as_deref() {
                None | Some("default") => ButtonVariant::Default,
                Some("primary") => ButtonVariant::Primary,
                Some("ghost") => ButtonVariant::Ghost,
                Some("danger") => ButtonVariant::Danger,
                Some("pill") => ButtonVariant::Pill,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.variant"),
                        format!("invalid button variant '{other}'"),
                    ));
                }
            };
            Ok(ViewNode::Button {
                props,
                label: get_req_string(table, "label", node_path)?,
                icon: get_opt_string(table, "icon", node_path)?,
                variant,
                disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
                active: get_opt_bool(table, "active", node_path)?.unwrap_or(false),
            })
        }
        "toggle" => Ok(ViewNode::Toggle {
            props,
            label: get_req_string(table, "label", node_path)?,
            description: get_opt_string(table, "description", node_path)?,
            checked: get_opt_bool(table, "checked", node_path)?.unwrap_or(false),
            disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, table, "on_change", node_path)?,
        }),
        "slider" => {
            let min = get_opt_f64(table, "min", node_path)?.unwrap_or(0.0);
            let max = get_opt_f64(table, "max", node_path)?.unwrap_or(100.0);
            if min > max {
                return Err(err(
                    node_path,
                    format!("slider min ({min}) must be <= max ({max})"),
                ));
            }
            let value = get_opt_f64(table, "value", node_path)?.unwrap_or(min);
            let ticks = lower_slider_ticks(table, node_path)?;
            Ok(ViewNode::Slider {
                props,
                label: get_opt_string(table, "label", node_path)?,
                min,
                max,
                step: get_opt_f64(table, "step", node_path)?,
                value,
                unit: get_opt_string(table, "unit", node_path)?,
                ticks,
                disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
                on_change: lower_opt_action(lua, table, "on_change", node_path)?,
                on_commit: lower_opt_action(lua, table, "on_commit", node_path)?,
            })
        }
        "dropdown" => Ok(ViewNode::Dropdown {
            props,
            label: get_opt_string(table, "label", node_path)?,
            selected: get_opt_string(table, "selected", node_path)?,
            options: lower_choice_options(table, node_path)?,
            placeholder: get_opt_string(table, "placeholder", node_path)?,
            disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, table, "on_change", node_path)?,
        }),
        "segmented" => Ok(ViewNode::Segmented {
            props,
            selected: get_opt_string(table, "selected", node_path)?,
            options: lower_choice_options(table, node_path)?,
            disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, table, "on_change", node_path)?,
        }),
        "text_field" => Ok(ViewNode::TextField {
            props,
            value: get_opt_string(table, "value", node_path)?.unwrap_or_default(),
            placeholder: get_opt_string(table, "placeholder", node_path)?,
            secret: get_opt_bool(table, "secret", node_path)?.unwrap_or(false),
            autofocus: get_opt_bool(table, "autofocus", node_path)?.unwrap_or(false),
            disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, table, "on_change", node_path)?,
            on_submit: lower_opt_action(lua, table, "on_submit", node_path)?,
        }),
        "number_field" => Ok(ViewNode::NumberField {
            props,
            label: get_opt_string(table, "label", node_path)?,
            value: get_opt_f64(table, "value", node_path)?.unwrap_or(0.0),
            min: get_opt_f64(table, "min", node_path)?,
            max: get_opt_f64(table, "max", node_path)?,
            step: get_opt_f64(table, "step", node_path)?,
            unit: get_opt_string(table, "unit", node_path)?,
            disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, table, "on_change", node_path)?,
            on_commit: lower_opt_action(lua, table, "on_commit", node_path)?,
        }),
        "progress" => Ok(ViewNode::Progress {
            props,
            fraction: get_opt_f32(table, "fraction", node_path)?
                .unwrap_or(0.0)
                .clamp(0.0, 1.0),
            tick: get_opt_f32(table, "tick", node_path)?,
            pulsing: get_opt_bool(table, "pulsing", node_path)?.unwrap_or(false),
            height: get_opt_f32(table, "height", node_path)?,
            color: get_opt_string(table, "color", node_path)?,
            track_color: get_opt_string(table, "track_color", node_path)?,
        }),
        "separator" => Ok(ViewNode::Separator {
            props,
            vertical: get_opt_bool(table, "vertical", node_path)?.unwrap_or(false),
        }),
        "menu_row" => Ok(ViewNode::MenuRow {
            props,
            label: get_req_string(table, "label", node_path)?,
            subtitle: get_opt_string(table, "subtitle", node_path)?,
            icon: get_opt_string(table, "icon", node_path)?,
            trailing_text: get_opt_string(table, "trailing_text", node_path)?,
            checked: get_opt_bool(table, "checked", node_path)?.unwrap_or(false),
            has_submenu: get_opt_bool(table, "has_submenu", node_path)?.unwrap_or(false),
            disabled: get_opt_bool(table, "disabled", node_path)?.unwrap_or(false),
            danger: get_opt_bool(table, "danger", node_path)?.unwrap_or(false),
        }),
        "canvas" => {
            let width = get_req_f32(table, "width", node_path)?;
            let height = get_req_f32(table, "height", node_path)?;
            let ops = lower_canvas_ops(table, node_path)?;
            Ok(ViewNode::Canvas {
                props,
                width,
                height,
                ops,
            })
        }
        unknown => Err(err(path, format!("unknown ViewNode kind '{unknown}'"))),
    }
}

fn lower_props(lua: &Lua, table: &Table, path: &str, kind: &str) -> Result<NodeProps, LuauError> {
    let style_table = match get_raw(table, "style", path)? {
        Value::Table(t) => Some(t),
        Value::Nil => None,
        other => {
            return Err(err(
                &format!("{path}.style"),
                format!("expected table, got {}", other.type_name()),
            ));
        }
    };
    let s = style_table.as_ref().unwrap_or(table);
    let align = if style_table.is_none() && kind == "text" {
        None
    } else {
        lower_opt_align(s, "align", path)?
    };

    let style = NodeStyle {
        width: get_opt_f32(s, "width", path)?,
        height: get_opt_f32(s, "height", path)?,
        min_width: get_opt_f32(s, "min_width", path)?,
        max_width: get_opt_f32(s, "max_width", path)?,
        min_height: get_opt_f32(s, "min_height", path)?,
        max_height: get_opt_f32(s, "max_height", path)?,
        flex: get_opt_f32(s, "flex", path)?,
        padding: lower_opt_insets(s, "padding", path)?,
        margin: lower_opt_insets(s, "margin", path)?,
        gap: get_opt_f32(s, "gap", path)?,
        align,
        justify: lower_opt_justify(s, "justify", path)?,
        clip: get_opt_bool(s, "clip", path)?.unwrap_or(false),
        opacity: get_opt_finite_f32(s, "opacity", path)?,
        bg: get_opt_string(s, "bg", path)?,
        border_color: get_opt_string(s, "border_color", path)?,
        border_width: get_opt_f32(s, "border_width", path)?,
        radius: get_opt_f32(s, "radius", path)?,
        color: get_opt_string(s, "color", path)?,
        font_family: get_opt_string(s, "font_family", path)?,
        font_size: get_opt_f32(s, "font_size", path)?,
        font_weight: lower_opt_font_weight(s, "font_weight", path)?,
        italic: get_opt_bool(s, "italic", path)?.unwrap_or(false),
        wrap: get_opt_bool(s, "wrap", path)?.unwrap_or(false),
        ellipsize: get_opt_bool(s, "ellipsize", path)?.unwrap_or(false),
        z_index: get_opt_i32(s, "z_index", path)?,
        x: get_opt_finite_f32(s, "x", path)?,
        y: get_opt_finite_f32(s, "y", path)?,
        translate_x: get_opt_finite_f32(s, "translate_x", path)?,
        translate_y: get_opt_finite_f32(s, "translate_y", path)?,
        scale: get_opt_finite_f32(s, "scale", path)?,
        rotate_deg: get_opt_finite_f32(s, "rotate_deg", path)?,
        origin: lower_opt_origin(s, "origin", path)?,
        press_scale: get_opt_non_neg_f32(s, "press_scale", path)?,
        motion: lower_opt_spring(s, "motion", path)?,
        transition: lower_opt_transition(s, "transition", path)?,
        matched_id: get_opt_string(s, "matched_id", path)?,
        matched_in_place: get_opt_bool(s, "matched_in_place", path)?.unwrap_or(false),
        enter_delay: get_opt_non_neg_f32(s, "enter_delay", path)?,
        loop_opacity: lower_opt_loop_opacity(s, "loop_opacity", path)?,
        loop_rotate: lower_opt_loop_rotate(s, "loop_rotate", path)?,
        effect_sequence: lower_opt_effect_sequence(s, "effect_sequence", path)?,
        clip_fade: lower_opt_clip_fade(s, "clip_fade", path)?,
        backdrop_blur: get_opt_non_neg_f32(s, "backdrop_blur", path)?,
        gradient: lower_opt_gradient(s, "gradient", path)?,
        shadow: lower_opt_shadows(s, "shadow", path)?,
        surface_effects: lower_opt_surface_effects(s, "surface_effects", path)?,
        hover_bg: get_opt_string(s, "hover_bg", path)?,
        hover_border: get_opt_string(s, "hover_border", path)?,
        raise: get_opt_bool(s, "raise", path)?.unwrap_or(false),
        cache: get_opt_bool(s, "cache", path)?.unwrap_or(false),
    };

    let events = ActionBinding {
        key: get_opt_string(table, "key", path)?,
        tooltip: get_opt_string(table, "tooltip", path)?,
        hit_region: get_opt_bool(table, "hit_region", path)?.unwrap_or(false),
        on_press: lower_opt_action(lua, table, "on_press", path)?,
        on_secondary_press: lower_opt_action(lua, table, "on_secondary_press", path)?,
        on_middle_press: lower_opt_action(lua, table, "on_middle_press", path)?,
        on_double_press: lower_opt_action(lua, table, "on_double_press", path)?,
        on_wheel: lower_opt_action(lua, table, "on_wheel", path)?,
        on_hover_change: lower_opt_action(lua, table, "on_hover_change", path)?,
        on_drag: lower_opt_action(lua, table, "on_drag", path)?,
        on_key: lower_opt_action(lua, table, "on_key", path)?,
    };

    Ok(NodeProps { style, events })
}

fn extract_child_values(
    table: &Table,
    path: &str,
    max_remaining_nodes: usize,
) -> Result<Vec<(Value, String)>, LuauError> {
    let mut out = Vec::new();
    match get_raw(table, "children", path)? {
        Value::Table(list) => {
            let len = list.raw_len();
            for i in 1..=len {
                let child_path = format!("{path}.children[{i}]");
                let child_val: Value = list
                    .raw_get(i)
                    .map_err(|e| err(&child_path, e.to_string()))?;
                if matches!(child_val, Value::Nil) {
                    continue;
                }
                if out.len() >= max_remaining_nodes {
                    return Err(err(
                        &child_path,
                        format!("ViewNode tree exceeds maximum node count ({MAX_VIEW_NODES})"),
                    ));
                }
                out.push((child_val, child_path));
            }
            out.reverse();
            return Ok(out);
        }
        Value::Nil => {}
        other => {
            return Err(err(
                &format!("{path}.children"),
                format!("expected table of child nodes, got {}", other.type_name()),
            ));
        }
    }

    // Fallback: check single `child` field or positional array entries 1..=#table
    let single = extract_opt_child_value(table, "child", path)?;
    if !single.is_empty() {
        return Ok(single);
    }

    let len = table.raw_len();
    for i in 1..=len {
        let child_path = format!("{path}[{i}]");
        let child_val: Value = table
            .raw_get(i)
            .map_err(|e| err(&child_path, e.to_string()))?;
        if matches!(child_val, Value::Nil) {
            continue;
        }
        if out.len() >= max_remaining_nodes {
            return Err(err(
                &child_path,
                format!("ViewNode tree exceeds maximum node count ({MAX_VIEW_NODES})"),
            ));
        }
        out.push((child_val, child_path));
    }
    out.reverse();
    Ok(out)
}

fn extract_opt_child_value(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Vec<(Value, String)>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(Vec::new()),
        val => Ok(vec![(val, format!("{path}.{key}"))]),
    }
}

fn lower_opt_action(
    lua: &Lua,
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<ActionRef>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let handler = s
                .to_str()
                .map_err(|e| err(&field_path, e.to_string()))?
                .to_owned();
            Ok(Some(ActionRef {
                handler,
                payload: None,
            }))
        }
        Value::Table(t) => {
            let handler = get_opt_string(&t, "handler", &field_path)?
                .or(get_opt_string(&t, "action", &field_path)?)
                .ok_or_else(|| {
                    err(
                        &field_path,
                        "action binding table requires a 'handler' string",
                    )
                })?;
            let payload = match get_raw(&t, "payload", &field_path)? {
                Value::Nil => None,
                val => Some(
                    lua.from_value::<serde_json::Value>(val)
                        .map_err(|e| err(&format!("{field_path}.payload"), e.to_string()))?,
                ),
            };
            Ok(Some(ActionRef { handler, payload }))
        }
        other => Err(err(
            &field_path,
            format!(
                "action binding must be a handler string or {{ handler, payload }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_insets(table: &Table, key: &str, path: &str) -> Result<Option<EdgeInsets>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Number(n) => Ok(Some(EdgeInsets::all(n as f32))),
        Value::Integer(n) => Ok(Some(EdgeInsets::all(n as f32))),
        Value::Table(t) => {
            if let Some(v) =
                get_opt_f32(&t, "v", &field_path)?.or(get_opt_f32(&t, "vertical", &field_path)?)
            {
                let h = get_opt_f32(&t, "h", &field_path)?
                    .or(get_opt_f32(&t, "horizontal", &field_path)?)
                    .unwrap_or(0.0);
                return Ok(Some(EdgeInsets::symmetric(v, h)));
            }
            if let Some(h) =
                get_opt_f32(&t, "h", &field_path)?.or(get_opt_f32(&t, "horizontal", &field_path)?)
            {
                return Ok(Some(EdgeInsets::symmetric(0.0, h)));
            }
            let top = get_opt_f32(&t, "top", &field_path)?.unwrap_or(0.0);
            let right = get_opt_f32(&t, "right", &field_path)?.unwrap_or(0.0);
            let bottom = get_opt_f32(&t, "bottom", &field_path)?.unwrap_or(0.0);
            let left = get_opt_f32(&t, "left", &field_path)?.unwrap_or(0.0);
            Ok(Some(EdgeInsets {
                top,
                right,
                bottom,
                left,
            }))
        }
        other => Err(err(
            &field_path,
            format!("expected number or insets table, got {}", other.type_name()),
        )),
    }
}

fn lower_opt_align(table: &Table, key: &str, path: &str) -> Result<Option<Align>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("start") => Ok(Some(Align::Start)),
        Some("center") => Ok(Some(Align::Center)),
        Some("end") => Ok(Some(Align::End)),
        Some("stretch") => Ok(Some(Align::Stretch)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid align '{other}'"),
        )),
    }
}

fn lower_opt_justify(table: &Table, key: &str, path: &str) -> Result<Option<Justify>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("start") => Ok(Some(Justify::Start)),
        Some("center") => Ok(Some(Justify::Center)),
        Some("end") => Ok(Some(Justify::End)),
        Some("space-between" | "space_between" | "between") => Ok(Some(Justify::SpaceBetween)),
        Some("space-around" | "space_around" | "around") => Ok(Some(Justify::SpaceAround)),
        Some("space-evenly" | "space_evenly" | "evenly") => Ok(Some(Justify::SpaceEvenly)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid justify '{other}'"),
        )),
    }
}

fn lower_opt_font_weight(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<FontWeight>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("thin") => Ok(Some(FontWeight::Thin)),
        Some("light") => Ok(Some(FontWeight::Light)),
        Some("normal" | "regular") => Ok(Some(FontWeight::Normal)),
        Some("medium") => Ok(Some(FontWeight::Medium)),
        Some("semibold" | "semi-bold" | "semi_bold") => Ok(Some(FontWeight::SemiBold)),
        Some("bold") => Ok(Some(FontWeight::Bold)),
        Some("extrabold" | "extra-bold" | "extra_bold") => Ok(Some(FontWeight::ExtraBold)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid font_weight '{other}'"),
        )),
    }
}

const VALID_SPRING_PRESETS: &[&str] = &[
    "instant", "snap", "settle", "reflow", "glide", "morph", "pop", "drift", "none",
];

fn validate_spring_preset(preset: &str, path: &str) -> Result<SpringSpec, LuauError> {
    if VALID_SPRING_PRESETS.contains(&preset) {
        Ok(SpringSpec::Preset(preset.to_owned()))
    } else {
        Err(err(
            path,
            format!(
                "invalid spring preset '{preset}', expected one of: {}",
                VALID_SPRING_PRESETS.join(", ")
            ),
        ))
    }
}

fn lower_opt_spring(table: &Table, key: &str, path: &str) -> Result<Option<SpringSpec>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let preset = s.to_str().map_err(|e| err(&field_path, e.to_string()))?;
            validate_spring_preset(&preset, &field_path).map(Some)
        }
        Value::Table(t) => {
            if let Some(preset) = get_opt_string(&t, "preset", &field_path)? {
                return validate_spring_preset(&preset, &format!("{field_path}.preset")).map(Some);
            }
            let duration = get_req_non_neg_f32(&t, "duration", &field_path)?;
            let bounce = get_opt_finite_f32(&t, "bounce", &field_path)?
                .unwrap_or(0.0)
                .clamp(-1.0, 1.0);
            Ok(Some(SpringSpec::Custom { duration, bounce }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected spring preset string or {{ duration, bounce? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_transition(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<TransitionSpec>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Table(t) => Ok(Some(TransitionSpec {
            opacity: get_opt_finite_f32(&t, "opacity", &field_path)?,
            scale: get_opt_finite_f32(&t, "scale", &field_path)?,
            offset_x: get_opt_finite_f32(&t, "offset_x", &field_path)?,
            offset_y: get_opt_finite_f32(&t, "offset_y", &field_path)?,
            blur: get_opt_non_neg_f32(&t, "blur", &field_path)?,
            enter_spring: lower_opt_spring(&t, "enter_spring", &field_path)?,
            exit_spring: lower_opt_spring(&t, "exit_spring", &field_path)?,
            enter_in_instant: get_opt_bool(&t, "enter_in_instant", &field_path)?.unwrap_or(false),
        })),
        other => Err(err(
            &field_path,
            format!("expected transition table, got {}", other.type_name()),
        )),
    }
}

fn lower_opt_loop_opacity(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<LoopOpacitySpec>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let period = get_opt_finite_f32(&t, "period", &field_path)?
                .ok_or_else(|| err(&format!("{field_path}.period"), "missing required number"))?
                .clamp(0.1, 3600.0);
            let low = get_opt_finite_f32(&t, "low", &field_path)?
                .unwrap_or_else(default_loop_opacity_low)
                .clamp(0.0, 1.0);
            let high = get_opt_finite_f32(&t, "high", &field_path)?
                .unwrap_or_else(default_loop_opacity_high)
                .clamp(0.0, 1.0);
            let fps = get_opt_finite_f32(&t, "fps", &field_path)?.map(|f| f.clamp(1.0, 60.0));
            Ok(Some(LoopOpacitySpec {
                period,
                low,
                high,
                fps,
            }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected {{ period, low?, high?, fps? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_loop_rotate(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<LoopRotateSpec>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let period = get_opt_finite_f32(&t, "period", &field_path)?
                .ok_or_else(|| err(&format!("{field_path}.period"), "missing required number"))?
                .clamp(0.1, 3600.0);
            let fps = get_opt_finite_f32(&t, "fps", &field_path)?.map(|f| f.clamp(1.0, 60.0));
            Ok(Some(LoopRotateSpec { period, fps }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected {{ period, fps? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn parse_effect_sequence_preset(raw: &str, path: &str) -> Result<EffectSequencePreset, LuauError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(EffectSequencePreset::None),
        "shake" => Ok(EffectSequencePreset::Shake),
        "jitter" => Ok(EffectSequencePreset::Jitter),
        "pop-up" | "pop_up" | "popup" => Ok(EffectSequencePreset::PopUp),
        other => Err(err(
            path,
            format!(
                "invalid effect_sequence preset '{other}', expected one of: shake, jitter, pop-up, none"
            ),
        )),
    }
}

fn lower_opt_effect_sequence(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<EffectSequenceSpec>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let raw = s.to_str().map_err(|e| err(&field_path, e.to_string()))?;
            let preset = parse_effect_sequence_preset(&raw, &field_path)?;
            Ok(Some(EffectSequenceSpec {
                preset,
                amplitude: None,
                trigger: None,
            }))
        }
        Value::Table(t) => {
            let raw = get_opt_string(&t, "preset", &field_path)?.ok_or_else(|| {
                err(
                    &format!("{field_path}.preset"),
                    "missing required preset string",
                )
            })?;
            let preset = parse_effect_sequence_preset(&raw, &format!("{field_path}.preset"))?;
            let amplitude =
                get_opt_finite_f32(&t, "amplitude", &field_path)?.map(|a| a.clamp(0.0, 32.0));
            let trigger = match get_raw(&t, "trigger", &field_path)? {
                Value::Nil => None,
                Value::Integer(n) => Some(n.max(0) as u32),
                Value::Number(n) if n.is_finite() => {
                    Some(n.clamp(0.0, f64::from(u32::MAX)).floor() as u32)
                }
                Value::Number(_) => {
                    return Err(err(
                        &format!("{field_path}.trigger"),
                        "expected finite number",
                    ));
                }
                other => {
                    return Err(err(
                        &format!("{field_path}.trigger"),
                        format!("expected number, got {}", other.type_name()),
                    ));
                }
            };
            Ok(Some(EffectSequenceSpec {
                preset,
                amplitude,
                trigger,
            }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected effect_sequence preset string or {{ preset, amplitude? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_origin(table: &Table, key: &str, path: &str) -> Result<Option<[f32; 2]>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let x = match get_opt_finite_f32(&t, "x", &field_path)? {
                Some(v) => v,
                None => get_pos_finite_f32(&t, 1, &field_path)?,
            };
            let y = match get_opt_finite_f32(&t, "y", &field_path)? {
                Some(v) => v,
                None => get_pos_finite_f32(&t, 2, &field_path)?,
            };
            Ok(Some([x, y]))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected {{ x, y }} or [x, y] origin table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_clip_fade(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<[f32; 4]>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Number(n) => {
            let v = validate_non_neg_f32(n, &field_path)?;
            Ok(Some([v, v, v, v]))
        }
        Value::Integer(n) => {
            let v = validate_non_neg_f32(n as f64, &field_path)?;
            Ok(Some([v, v, v, v]))
        }
        Value::Table(t) => {
            let len = t.raw_len();
            if len == 4 {
                Ok(Some([
                    get_pos_non_neg_f32(&t, 1, &field_path)?,
                    get_pos_non_neg_f32(&t, 2, &field_path)?,
                    get_pos_non_neg_f32(&t, 3, &field_path)?,
                    get_pos_non_neg_f32(&t, 4, &field_path)?,
                ]))
            } else if len > 0 {
                Err(err(
                    &field_path,
                    format!("clip_fade array must have 4 elements, got {len}"),
                ))
            } else {
                let left = get_opt_non_neg_f32(&t, "left", &field_path)?.unwrap_or(0.0);
                let top = get_opt_non_neg_f32(&t, "top", &field_path)?.unwrap_or(0.0);
                let right = get_opt_non_neg_f32(&t, "right", &field_path)?.unwrap_or(0.0);
                let bottom = get_opt_non_neg_f32(&t, "bottom", &field_path)?.unwrap_or(0.0);
                Ok(Some([left, top, right, bottom]))
            }
        }
        other => Err(err(
            &field_path,
            format!(
                "expected number or 4-element clip_fade table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_gradient(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<LinearGradientSpec>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let angle_deg = get_opt_finite_f32(&t, "angle_deg", &field_path)?.unwrap_or(0.0);
            let stops_path = format!("{field_path}.stops");
            let stops_table = match get_raw(&t, "stops", &field_path)? {
                Value::Table(list) => list,
                Value::Nil => return Err(err(&stops_path, "missing required field 'stops'")),
                other => {
                    return Err(err(
                        &stops_path,
                        format!("expected stops array table, got {}", other.type_name()),
                    ));
                }
            };
            let len = stops_table.raw_len();
            if len == 0 {
                return Err(err(
                    &stops_path,
                    "gradient stops must contain at least one stop",
                ));
            }
            let mut stops = Vec::with_capacity(len);
            for i in 1..=len {
                let stop_path = format!("{stops_path}[{i}]");
                let stop_t = match stops_table
                    .raw_get::<Value>(i)
                    .map_err(|e| err(&stop_path, e.to_string()))?
                {
                    Value::Table(st) => st,
                    other => {
                        return Err(err(
                            &stop_path,
                            format!(
                                "gradient stop must be a table {{ pos, color }}, got {}",
                                other.type_name()
                            ),
                        ));
                    }
                };
                let pos = match get_opt_finite_f32(&stop_t, "pos", &stop_path)? {
                    Some(v) => v,
                    None => get_pos_finite_f32(&stop_t, 1, &stop_path)?,
                };
                if !(0.0..=1.0).contains(&pos) {
                    return Err(err(
                        &format!("{stop_path}.pos"),
                        format!("gradient stop pos must be in [0.0, 1.0], got {pos}"),
                    ));
                }
                let color = match get_opt_string(&stop_t, "color", &stop_path)? {
                    Some(c) => c,
                    None => match stop_t
                        .raw_get::<Value>(2)
                        .map_err(|e| err(&stop_path, e.to_string()))?
                    {
                        Value::String(s) => s
                            .to_str()
                            .map_err(|e| err(&stop_path, e.to_string()))?
                            .to_owned(),
                        _ => {
                            return Err(err(
                                &format!("{stop_path}.color"),
                                "missing required field 'color'",
                            ));
                        }
                    },
                };
                stops.push(LinearGradientStop { pos, color });
            }
            Ok(Some(LinearGradientSpec { angle_deg, stops }))
        }
        other => Err(err(
            &field_path,
            format!("expected gradient table, got {}", other.type_name()),
        )),
    }
}

fn lower_single_shadow(table: &Table, path: &str) -> Result<BoxShadowSpec, LuauError> {
    Ok(BoxShadowSpec {
        x: get_opt_finite_f32(table, "x", path)?.unwrap_or(0.0),
        y: get_opt_finite_f32(table, "y", path)?.unwrap_or(0.0),
        blur: get_opt_non_neg_f32(table, "blur", path)?.unwrap_or(0.0),
        spread: get_opt_finite_f32(table, "spread", path)?.unwrap_or(0.0),
        color: get_req_string(table, "color", path)?,
        inset: get_opt_bool(table, "inset", path)?.unwrap_or(false),
    })
}

fn lower_opt_shadows(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<Vec<BoxShadowSpec>>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let len = t.raw_len();
            if len == 0 {
                let mut has_shadow_field = false;
                for field in ["color", "x", "y", "blur", "spread", "inset"] {
                    if !matches!(get_raw(&t, field, &field_path)?, Value::Nil) {
                        has_shadow_field = true;
                        break;
                    }
                }
                if has_shadow_field {
                    return Ok(Some(vec![lower_single_shadow(&t, &field_path)?]));
                }
                return Ok(Some(Vec::new()));
            }
            let mut shadows = Vec::with_capacity(len);
            for i in 1..=len {
                let item_path = format!("{field_path}[{i}]");
                let item = match t
                    .raw_get::<Value>(i)
                    .map_err(|e| err(&item_path, e.to_string()))?
                {
                    Value::Table(st) => st,
                    Value::Nil => continue,
                    other => {
                        return Err(err(
                            &item_path,
                            format!("box shadow must be a table, got {}", other.type_name()),
                        ));
                    }
                };
                shadows.push(lower_single_shadow(&item, &item_path)?);
            }
            Ok(Some(shadows))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected box shadow table or list of shadows, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_surface_effects(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<SurfaceEffectsRole>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("none") => Ok(Some(SurfaceEffectsRole::None)),
        Some("panel") => Ok(Some(SurfaceEffectsRole::Panel)),
        Some("card") => Ok(Some(SurfaceEffectsRole::Card)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid surface_effects '{other}', expected 'none', 'panel', or 'card'"),
        )),
    }
}

fn parse_align_axis(raw: &str, path: &str) -> Result<Align, LuauError> {
    match raw {
        "start" | "left" | "top" => Ok(Align::Start),
        "center" => Ok(Align::Center),
        "end" | "right" | "bottom" => Ok(Align::End),
        other => Err(err(
            path,
            format!("invalid anchor alignment '{other}', expected 'start', 'center', or 'end'"),
        )),
    }
}

fn lower_opt_image_anchor(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<ImageAnchor>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let raw = s.to_str().map_err(|e| err(&field_path, e.to_string()))?;
            let anchor = match &*raw {
                "center" => ImageAnchor::Center,
                "top" => ImageAnchor::Top,
                "bottom" => ImageAnchor::Bottom,
                "left" => ImageAnchor::Left,
                "right" => ImageAnchor::Right,
                "top-left" | "top_left" => ImageAnchor::TopLeft,
                "top-right" | "top_right" => ImageAnchor::TopRight,
                "bottom-left" | "bottom_left" => ImageAnchor::BottomLeft,
                "bottom-right" | "bottom_right" => ImageAnchor::BottomRight,
                other => {
                    return Err(err(&field_path, format!("invalid image anchor '{other}'")));
                }
            };
            Ok(Some(anchor))
        }
        Value::Table(t) => {
            if t.raw_len() != 2 {
                return Err(err(
                    &field_path,
                    format!(
                        "image anchor pair must have 2 elements, got {}",
                        t.raw_len()
                    ),
                ));
            }
            let x_str = match t
                .raw_get::<Value>(1)
                .map_err(|e| err(&format!("{field_path}[1]"), e.to_string()))?
            {
                Value::String(s) => s
                    .to_str()
                    .map_err(|e| err(&format!("{field_path}[1]"), e.to_string()))?
                    .to_owned(),
                other => {
                    return Err(err(
                        &format!("{field_path}[1]"),
                        format!("expected alignment string, got {}", other.type_name()),
                    ));
                }
            };
            let y_str = match t
                .raw_get::<Value>(2)
                .map_err(|e| err(&format!("{field_path}[2]"), e.to_string()))?
            {
                Value::String(s) => s
                    .to_str()
                    .map_err(|e| err(&format!("{field_path}[2]"), e.to_string()))?
                    .to_owned(),
                other => {
                    return Err(err(
                        &format!("{field_path}[2]"),
                        format!("expected alignment string, got {}", other.type_name()),
                    ));
                }
            };
            let ax = parse_align_axis(&x_str, &format!("{field_path}[1]"))?;
            let ay = parse_align_axis(&y_str, &format!("{field_path}[2]"))?;
            let anchor = match (ax, ay) {
                (Align::Start, Align::Start) => ImageAnchor::TopLeft,
                (Align::Center, Align::Start) => ImageAnchor::Top,
                (Align::End, Align::Start) => ImageAnchor::TopRight,
                (Align::Start, Align::Center) => ImageAnchor::Left,
                (Align::Center, Align::Center) => ImageAnchor::Center,
                (Align::End, Align::Center) => ImageAnchor::Right,
                (Align::Start, Align::End) => ImageAnchor::BottomLeft,
                (Align::Center, Align::End) => ImageAnchor::Bottom,
                (Align::End, Align::End) => ImageAnchor::BottomRight,
                _ => ImageAnchor::Center,
            };
            Ok(Some(anchor))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected image anchor string or [x_align, y_align] pair, got {}",
                other.type_name()
            ),
        )),
    }
}

fn parse_text_align(raw: Option<&str>, path: &str) -> Result<TextAlign, LuauError> {
    match raw {
        None | Some("left" | "start") => Ok(TextAlign::Left),
        Some("center") => Ok(TextAlign::Center),
        Some("right" | "end") => Ok(TextAlign::Right),
        Some(other) => Err(err(path, format!("invalid text align '{other}'"))),
    }
}

fn lower_choice_options(table: &Table, path: &str) -> Result<Vec<ChoiceOption>, LuauError> {
    let field_path = format!("{path}.options");
    let list = match get_raw(table, "options", path)? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &field_path,
                format!("expected options table, got {}", other.type_name()),
            ));
        }
    };
    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let item_path = format!("{field_path}[{i}]");
        match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::String(s) => {
                let text = s
                    .to_str()
                    .map_err(|e| err(&item_path, e.to_string()))?
                    .to_owned();
                out.push(ChoiceOption {
                    value: text.clone(),
                    label: text,
                    icon: None,
                    disabled: false,
                });
            }
            Value::Table(t) => {
                let value = get_req_string(&t, "value", &item_path)?;
                let label =
                    get_opt_string(&t, "label", &item_path)?.unwrap_or_else(|| value.clone());
                out.push(ChoiceOption {
                    value,
                    label,
                    icon: get_opt_string(&t, "icon", &item_path)?,
                    disabled: get_opt_bool(&t, "disabled", &item_path)?.unwrap_or(false),
                });
            }
            other => {
                return Err(err(
                    &item_path,
                    format!("expected string or option table, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok(out)
}

fn lower_slider_ticks(table: &Table, path: &str) -> Result<Vec<SliderTick>, LuauError> {
    let field_path = format!("{path}.ticks");
    let list = match get_raw(table, "ticks", path)? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &field_path,
                format!("expected ticks table, got {}", other.type_name()),
            ));
        }
    };
    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let item_path = format!("{field_path}[{i}]");
        match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::Number(v) => out.push(SliderTick {
                value: v,
                label: None,
            }),
            Value::Integer(v) => out.push(SliderTick {
                value: v as f64,
                label: None,
            }),
            Value::Table(t) => out.push(SliderTick {
                value: get_req_f64(&t, "value", &item_path)?,
                label: get_opt_string(&t, "label", &item_path)?,
            }),
            other => {
                return Err(err(
                    &item_path,
                    format!("expected number or tick table, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok(out)
}

fn lower_canvas_ops(table: &Table, path: &str) -> Result<Vec<CanvasOp>, LuauError> {
    let ops_val = match get_raw(table, "ops", path)? {
        Value::Nil => get_raw(table, "draw", path)?,
        val => val,
    };
    let list = match ops_val {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &format!("{path}.ops"),
                format!(
                    "expected array table of draw ops, got {}",
                    other.type_name()
                ),
            ));
        }
    };

    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let op_path = format!("{path}.ops[{i}]");
        let item = match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&op_path, e.to_string()))?
        {
            Value::Table(t) => t,
            Value::Nil => continue,
            other => {
                return Err(err(
                    &op_path,
                    format!("canvas op must be a table, got {}", other.type_name()),
                ));
            }
        };

        let op_kind = get_opt_string(&item, "op", &op_path)?
            .or(get_opt_string(&item, "kind", &op_path)?)
            .or(get_opt_string(&item, "type", &op_path)?)
            .or_else(|| match item.raw_get::<Value>(1) {
                Ok(Value::String(s)) => s.to_str().ok().map(|v| v.to_owned()),
                _ => None,
            })
            .ok_or_else(|| {
                err(
                    &op_path,
                    "canvas op missing kind ('op', 'kind', or positional [1])",
                )
            })?;

        let parsed = match op_kind.as_str() {
            "rect" => CanvasOp::Rect {
                x: get_opt_f32(&item, "x", &op_path)?.unwrap_or(0.0),
                y: get_opt_f32(&item, "y", &op_path)?.unwrap_or(0.0),
                width: get_req_f32(&item, "width", &op_path)?,
                height: get_req_f32(&item, "height", &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
                radius: get_opt_f32(&item, "radius", &op_path)?,
            },
            "circle" => CanvasOp::Circle {
                cx: get_opt_f32(&item, "cx", &op_path)?
                    .or(get_opt_f32(&item, "x", &op_path)?)
                    .unwrap_or(0.0),
                cy: get_opt_f32(&item, "cy", &op_path)?
                    .or(get_opt_f32(&item, "y", &op_path)?)
                    .unwrap_or(0.0),
                radius: get_req_f32(&item, "radius", &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "arc" => CanvasOp::Arc {
                cx: get_opt_f32(&item, "cx", &op_path)?
                    .or(get_opt_f32(&item, "x", &op_path)?)
                    .unwrap_or(0.0),
                cy: get_opt_f32(&item, "cy", &op_path)?
                    .or(get_opt_f32(&item, "y", &op_path)?)
                    .unwrap_or(0.0),
                radius: get_req_f32(&item, "radius", &op_path)?,
                start_angle: get_req_f32(&item, "start_angle", &op_path)?,
                end_angle: get_req_f32(&item, "end_angle", &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "line" => CanvasOp::Line {
                x1: get_req_f32(&item, "x1", &op_path)?,
                y1: get_req_f32(&item, "y1", &op_path)?,
                x2: get_req_f32(&item, "x2", &op_path)?,
                y2: get_req_f32(&item, "y2", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?
                    .unwrap_or_else(|| "bar.fg".to_owned()),
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "polyline" => CanvasOp::Polyline {
                points: lower_canvas_points(&item, &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?
                    .unwrap_or_else(|| "bar.fg".to_owned()),
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
                closed: get_opt_bool(&item, "closed", &op_path)?.unwrap_or(false),
            },
            "polygon" | "poly" => CanvasOp::Polygon {
                points: lower_canvas_points(&item, &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "text" => CanvasOp::Text {
                x: get_opt_f32(&item, "x", &op_path)?.unwrap_or(0.0),
                y: get_opt_f32(&item, "y", &op_path)?.unwrap_or(0.0),
                text: get_req_string(&item, "text", &op_path)?,
                color: get_opt_string(&item, "color", &op_path)?,
                font_size: get_opt_f32(&item, "font_size", &op_path)?,
                font_family: get_opt_string(&item, "font_family", &op_path)?,
                align: parse_text_align(
                    get_opt_string(&item, "align", &op_path)?.as_deref(),
                    &format!("{op_path}.align"),
                )?,
            },
            "pixels" => {
                let width = get_req_u32(&item, "width", &op_path)?;
                let height = get_req_u32(&item, "height", &op_path)?;
                let rgba = lower_bytes(&item, "rgba", &op_path)?;
                let expected = (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4);
                if rgba.len() != expected {
                    return Err(err(
                        &format!("{op_path}.rgba"),
                        format!(
                            "pixels rgba length {} does not match {width}x{height}x4 ({expected})",
                            rgba.len()
                        ),
                    ));
                }
                CanvasOp::Pixels {
                    x: get_opt_f32(&item, "x", &op_path)?.unwrap_or(0.0),
                    y: get_opt_f32(&item, "y", &op_path)?.unwrap_or(0.0),
                    width,
                    height,
                    draw_width: get_opt_f32(&item, "draw_width", &op_path)?,
                    draw_height: get_opt_f32(&item, "draw_height", &op_path)?,
                    rgba,
                }
            }
            unknown => {
                return Err(err(&op_path, format!("unknown canvas op '{unknown}'")));
            }
        };
        out.push(parsed);
    }
    Ok(out)
}

fn lower_canvas_points(table: &Table, path: &str) -> Result<Vec<CanvasPoint>, LuauError> {
    let field_path = format!("{path}.points");
    let list = match get_raw(table, "points", path)? {
        Value::Table(t) => t,
        Value::Nil => return Ok(Vec::new()),
        other => {
            return Err(err(
                &field_path,
                format!("expected points array table, got {}", other.type_name()),
            ));
        }
    };
    let mut points = Vec::new();
    for i in 1..=list.raw_len() {
        let pt_path = format!("{field_path}[{i}]");
        let pt_table = match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&pt_path, e.to_string()))?
        {
            Value::Table(t) => t,
            other => {
                return Err(err(
                    &pt_path,
                    format!(
                        "point must be {{ x, y }} or {{ x = .., y = .. }}, got {}",
                        other.type_name()
                    ),
                ));
            }
        };
        let x = match get_opt_f32(&pt_table, "x", &pt_path)? {
            Some(v) => v,
            None => get_pos_f32(&pt_table, 1, &pt_path)?,
        };
        let y = match get_opt_f32(&pt_table, "y", &pt_path)? {
            Some(v) => v,
            None => get_pos_f32(&pt_table, 2, &pt_path)?,
        };
        points.push(CanvasPoint { x, y });
    }
    Ok(points)
}

fn lower_bytes(table: &Table, key: &str, path: &str) -> Result<Vec<u8>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Buffer(buf) => Ok(buf.to_vec()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        Value::Table(t) => {
            let len = t.raw_len();
            let mut bytes = Vec::with_capacity(len);
            for i in 1..=len {
                let val: Value = t
                    .raw_get(i)
                    .map_err(|e| err(&format!("{field_path}[{i}]"), e.to_string()))?;
                let byte = match val {
                    Value::Integer(n) if (0..=255).contains(&n) => n as u8,
                    Value::Number(n) if (0.0..=255.0).contains(&n) => n as u8,
                    other => {
                        return Err(err(
                            &format!("{field_path}[{i}]"),
                            format!("expected byte 0..=255, got {}", other.type_name()),
                        ));
                    }
                };
                bytes.push(byte);
            }
            Ok(bytes)
        }
        other => Err(err(
            &field_path,
            format!(
                "expected buffer, string, or byte array, got {}",
                other.type_name()
            ),
        )),
    }
}

// ============================================================================
// Primitive Field Extractors
// ============================================================================

fn get_raw(table: &Table, key: &str, path: &str) -> Result<Value, LuauError> {
    table
        .raw_get::<Value>(key)
        .map_err(|e| err(&format!("{path}.{key}"), e.to_string()))
}

fn get_opt_string(table: &Table, key: &str, path: &str) -> Result<Option<String>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => s
            .to_str()
            .map(|v| Some(v.to_owned()))
            .map_err(|e| err(&format!("{path}.{key}"), e.to_string())),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected string, got {}", other.type_name()),
        )),
    }
}

fn get_req_string(table: &Table, key: &str, path: &str) -> Result<String, LuauError> {
    get_opt_string(table, key, path)?.ok_or_else(|| {
        err(
            &format!("{path}.{key}"),
            format!("missing required field '{key}'"),
        )
    })
}

fn get_opt_bool(table: &Table, key: &str, path: &str) -> Result<Option<bool>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Boolean(b) => Ok(Some(b)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected boolean, got {}", other.type_name()),
        )),
    }
}

fn get_opt_f64(table: &Table, key: &str, path: &str) -> Result<Option<f64>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Number(n) => Ok(Some(n)),
        Value::Integer(n) => Ok(Some(n as f64)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected number, got {}", other.type_name()),
        )),
    }
}

fn get_req_f64(table: &Table, key: &str, path: &str) -> Result<f64, LuauError> {
    get_opt_f64(table, key, path)?.ok_or_else(|| {
        err(
            &format!("{path}.{key}"),
            format!("missing required field '{key}'"),
        )
    })
}

fn get_opt_f32(table: &Table, key: &str, path: &str) -> Result<Option<f32>, LuauError> {
    Ok(get_opt_f64(table, key, path)?.map(|v| v as f32))
}

fn get_req_f32(table: &Table, key: &str, path: &str) -> Result<f32, LuauError> {
    Ok(get_req_f64(table, key, path)? as f32)
}

fn get_pos_f32(table: &Table, index: usize, path: &str) -> Result<f32, LuauError> {
    match table
        .raw_get::<Value>(index)
        .map_err(|e| err(path, e.to_string()))?
    {
        Value::Number(n) => Ok(n as f32),
        Value::Integer(n) => Ok(n as f32),
        other => Err(err(
            path,
            format!(
                "expected number at index {index}, got {}",
                other.type_name()
            ),
        )),
    }
}

fn get_opt_i32(table: &Table, key: &str, path: &str) -> Result<Option<i32>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Integer(n) => i32::try_from(n).map(Some).map_err(|_| {
            err(
                &format!("{path}.{key}"),
                format!("integer {n} out of i32 range"),
            )
        }),
        Value::Number(n) => Ok(Some(n as i32)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected integer, got {}", other.type_name()),
        )),
    }
}

fn get_opt_u32(table: &Table, key: &str, path: &str) -> Result<Option<u32>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Integer(n) if n >= 0 => Ok(Some(n as u32)),
        Value::Number(n) if n >= 0.0 => Ok(Some(n as u32)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected non-negative integer, got {}", other.type_name()),
        )),
    }
}

fn get_req_u32(table: &Table, key: &str, path: &str) -> Result<u32, LuauError> {
    get_opt_u32(table, key, path)?.ok_or_else(|| {
        err(
            &format!("{path}.{key}"),
            format!("missing required field '{key}'"),
        )
    })
}

fn validate_finite_f32(raw: f64, path: &str) -> Result<f32, LuauError> {
    let v = raw as f32;
    if !raw.is_finite() || !v.is_finite() {
        return Err(err(path, format!("expected finite number, got {raw}")));
    }
    Ok(v)
}

fn validate_non_neg_f32(raw: f64, path: &str) -> Result<f32, LuauError> {
    let v = validate_finite_f32(raw, path)?;
    if v < 0.0 {
        return Err(err(path, format!("expected number >= 0.0, got {v}")));
    }
    Ok(v)
}

fn validate_pos_f32(raw: f64, path: &str) -> Result<f32, LuauError> {
    let v = validate_finite_f32(raw, path)?;
    if v <= 0.0 {
        return Err(err(path, format!("expected number > 0.0, got {v}")));
    }
    Ok(v)
}

fn get_opt_finite_f32(table: &Table, key: &str, path: &str) -> Result<Option<f32>, LuauError> {
    match get_opt_f64(table, key, path)? {
        None => Ok(None),
        Some(raw) => validate_finite_f32(raw, &format!("{path}.{key}")).map(Some),
    }
}

fn get_opt_non_neg_f32(table: &Table, key: &str, path: &str) -> Result<Option<f32>, LuauError> {
    match get_opt_f64(table, key, path)? {
        None => Ok(None),
        Some(raw) => validate_non_neg_f32(raw, &format!("{path}.{key}")).map(Some),
    }
}

fn get_req_non_neg_f32(table: &Table, key: &str, path: &str) -> Result<f32, LuauError> {
    let raw = get_req_f64(table, key, path)?;
    validate_non_neg_f32(raw, &format!("{path}.{key}"))
}

fn get_opt_pos_f32(table: &Table, key: &str, path: &str) -> Result<Option<f32>, LuauError> {
    match get_opt_f64(table, key, path)? {
        None => Ok(None),
        Some(raw) => validate_pos_f32(raw, &format!("{path}.{key}")).map(Some),
    }
}

fn get_pos_finite_f32(table: &Table, index: usize, path: &str) -> Result<f32, LuauError> {
    let item_path = format!("{path}[{index}]");
    match table
        .raw_get::<Value>(index)
        .map_err(|e| err(&item_path, e.to_string()))?
    {
        Value::Number(n) => validate_finite_f32(n, &item_path),
        Value::Integer(n) => validate_finite_f32(n as f64, &item_path),
        other => Err(err(
            &item_path,
            format!(
                "expected finite number at index {index}, got {}",
                other.type_name()
            ),
        )),
    }
}

fn get_pos_non_neg_f32(table: &Table, index: usize, path: &str) -> Result<f32, LuauError> {
    let item_path = format!("{path}[{index}]");
    let v = get_pos_finite_f32(table, index, path)?;
    if v < 0.0 {
        return Err(err(&item_path, format!("expected number >= 0.0, got {v}")));
    }
    Ok(v)
}
