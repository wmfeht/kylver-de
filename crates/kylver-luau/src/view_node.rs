// SPDX-License-Identifier: MIT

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
    /// Accessible name for actions whose visible content is an icon or a short value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y_label: Option<String>,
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
    /// Notify when the drawn layout settles at zero width or height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_collapsed: Option<Box<ActionRef>>,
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
        /// Whether the row declares a checked state, even when currently unchecked.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        checkable: bool,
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

    /// Builds a compact stale/timeout badge rendered when a widget stalls before producing any
    /// cached bar view.
    #[must_use]
    pub fn stale_badge(extension_id: &str, reason: &str) -> Self {
        Self::BarIconButton {
            props: NodeProps {
                style: NodeStyle {
                    color: Some("warning".to_owned()),
                    opacity: Some(0.65),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some(format!("stale:{extension_id}")),
                    tooltip: Some(format!(
                        "Extension '{extension_id}' unresponsive (stale): {reason}"
                    )),
                    ..ActionBinding::default()
                },
            },
            glyph: Some("\u{f017}".to_owned()),
            svg: None,
            font_family: None,
            slot: BarSlotKind::Status,
            active: false,
            opacity: Some(0.65),
            color: Some("warning".to_owned()),
            label: None,
        }
    }

    /// Returns this node dimmed with a stale-status tooltip while preserving the last good value.
    #[must_use]
    pub fn with_stale_hint(mut self, extension_id: &str, reason: &str) -> Self {
        let props = self.props_mut();
        let opacity = props.style.opacity.unwrap_or(1.0);
        props.style.opacity = Some(opacity.min(0.6));
        let suffix = format!("stale: {reason}");
        props.events.tooltip = Some(match props.events.tooltip.take() {
            Some(existing) if !existing.is_empty() => format!("{existing} ({suffix})"),
            _ => format!("Extension '{extension_id}' ({suffix})"),
        });
        self
    }

    fn props_mut(&mut self) -> &mut NodeProps {
        match self {
            Self::Row { props, .. }
            | Self::Col { props, .. }
            | Self::Stack { props, .. }
            | Self::Spacer { props, .. }
            | Self::Scroll { props, .. }
            | Self::Grid { props, .. }
            | Self::Box { props, .. }
            | Self::BarIconButton { props, .. }
            | Self::Text { props, .. }
            | Self::Icon { props, .. }
            | Self::Marquee { props, .. }
            | Self::Image { props, .. }
            | Self::Dot { props, .. }
            | Self::Button { props, .. }
            | Self::Toggle { props, .. }
            | Self::Slider { props, .. }
            | Self::Dropdown { props, .. }
            | Self::Segmented { props, .. }
            | Self::TextField { props, .. }
            | Self::NumberField { props, .. }
            | Self::Progress { props, .. }
            | Self::PanelHero { props, .. }
            | Self::SectionHeader { props, .. }
            | Self::Separator { props, .. }
            | Self::MenuRow { props, .. }
            | Self::Canvas { props, .. } => props,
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

mod canvas;
mod constructors;
mod fields;
mod leaf;
mod style;
pub use constructors::register_ui_module;
use fields::*;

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
        let Some((value, path)) = current.take() else {
            return Err(err(root_path, "internal ViewNode lowering state error"));
        };
        if stack.len() > MAX_VIEW_NODE_DEPTH {
            return Err(err(
                &path,
                format!("ViewNode tree exceeds maximum nesting depth ({MAX_VIEW_NODE_DEPTH})"),
            ));
        }
        budget.take_node(&path)?;

        let completed = match lower_single_step(lua, value, &path, &budget)? {
            LoweredStep::Parent(mut frame) => {
                if let Some(next_child) = frame.remaining_children.pop() {
                    stack.push(frame);
                    current = Some(next_child);
                    continue;
                }
                frame.parent.finish()
            }
            LoweredStep::Leaf(node) => node,
        };
        if let Some(node) = attach_and_unwind(&mut stack, completed, &mut current) {
            return Ok(node);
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

    let kind: String = field(&table, "__node", path)
        .opt_string()?
        .or(field(&table, "node", path).opt_string()?)
        .or(field(&table, "type", path).opt_string()?)
        .ok_or_else(|| {
            err(
                path,
                "missing node kind ('__node' / 'node' / 'type'); construct nodes via ui.*",
            )
        })?;

    let node_path = format!("{path}.{kind}");
    let props = style::lower_props(lua, &table, &node_path, kind.as_str())?;

    match kind.as_str() {
        "row" | "col" | "stack" | "box" => {
            let remaining_children =
                extract_child_values(&table, &node_path, budget.remaining_nodes)?;
            let children = Vec::with_capacity(remaining_children.len());
            let parent = match kind.as_str() {
                "row" => PendingParent::Row { props, children },
                "col" => PendingParent::Col { props, children },
                "stack" => PendingParent::Stack { props, children },
                _ => PendingParent::Box { props, children },
            };
            Ok(LoweredStep::Parent(LowerFrame {
                parent,
                remaining_children,
            }))
        }
        "scroll" => lower_scroll(&table, &node_path, props, budget),
        "grid" => lower_grid(&table, &node_path, props, budget),
        "panel_hero" | "section_header" => lower_header(&table, &node_path, props, &kind),
        _ => leaf::Leaf {
            lua,
            table: &table,
            node_path: &node_path,
        }
        .lower(&kind, props, path)
        .map(LoweredStep::Leaf),
    }
}

fn lower_scroll(
    table: &Table,
    node_path: &str,
    props: NodeProps,
    budget: &LoweringBudget,
) -> Result<LoweredStep, LuauError> {
    let axis = match field(table, "axis", node_path).opt_string()?.as_deref() {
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
    let remaining_children = extract_child_values(table, node_path, budget.remaining_nodes)?;
    Ok(LoweredStep::Parent(LowerFrame {
        parent: PendingParent::Scroll {
            props,
            axis,
            children: Vec::with_capacity(remaining_children.len()),
        },
        remaining_children,
    }))
}

fn lower_grid(
    table: &Table,
    node_path: &str,
    props: NodeProps,
    budget: &LoweringBudget,
) -> Result<LoweredStep, LuauError> {
    let columns = field(table, "columns", node_path).opt_u32()?.unwrap_or(2);
    if columns == 0 {
        return Err(err(&format!("{node_path}.columns"), "columns must be >= 1"));
    }
    let remaining_children = extract_child_values(table, node_path, budget.remaining_nodes)?;
    Ok(LoweredStep::Parent(LowerFrame {
        parent: PendingParent::Grid {
            props,
            columns,
            row_gap: field(table, "row_gap", node_path).opt_f32()?,
            col_gap: field(table, "col_gap", node_path).opt_f32()?,
            children: Vec::with_capacity(remaining_children.len()),
        },
        remaining_children,
    }))
}

fn lower_header(
    table: &Table,
    node_path: &str,
    props: NodeProps,
    kind: &str,
) -> Result<LoweredStep, LuauError> {
    let remaining_children = extract_opt_child_value(table, "trailing", node_path)?;
    let parent = if kind == "panel_hero" {
        PendingParent::PanelHero {
            props,
            icon: field(table, "icon", node_path).opt_string()?,
            icon_font_family: field(table, "icon_font_family", node_path).opt_string()?,
            icon_size: field(table, "icon_size", node_path).opt_f32()?,
            title: field(table, "title", node_path).req_string()?,
            subtitle: field(table, "subtitle", node_path).opt_string()?,
            trailing: None,
        }
    } else {
        PendingParent::SectionHeader {
            props,
            title: field(table, "title", node_path).req_string()?,
            trailing: None,
        }
    };
    Ok(LoweredStep::Parent(LowerFrame {
        parent,
        remaining_children,
    }))
}

fn extract_child_values(
    table: &Table,
    path: &str,
    max_remaining_nodes: usize,
) -> Result<Vec<(Value, String)>, LuauError> {
    match field(table, "children", path).raw()? {
        Value::Table(list) => {
            return child_array(&list, &format!("{path}.children"), max_remaining_nodes);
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
    child_array(table, path, max_remaining_nodes)
}

fn child_array(
    table: &Table,
    path: &str,
    max_remaining_nodes: usize,
) -> Result<Vec<(Value, String)>, LuauError> {
    let mut out = Vec::new();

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
    match field(table, key, path).raw()? {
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
    match field(table, key, path).raw()? {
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
            let handler = field(&t, "handler", &field_path)
                .opt_string()?
                .or(field(&t, "action", &field_path).opt_string()?)
                .ok_or_else(|| {
                    err(
                        &field_path,
                        "action binding table requires a 'handler' string",
                    )
                })?;
            let payload = match field(&t, "payload", &field_path).raw()? {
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

fn parse_text_align(raw: Option<&str>, path: &str) -> Result<TextAlign, LuauError> {
    match raw {
        None | Some("left" | "start") => Ok(TextAlign::Left),
        Some("center") => Ok(TextAlign::Center),
        Some("right" | "end") => Ok(TextAlign::Right),
        Some(other) => Err(err(path, format!("invalid text align '{other}'"))),
    }
}
