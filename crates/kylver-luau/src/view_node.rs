// SPDX-License-Identifier: MIT

use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::{Deserialize, Serialize};

use crate::error::LuauError;

pub const MAX_VIEW_NODE_DEPTH: usize = 64;

pub const MAX_VIEW_NODES: usize = 16_384;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionRef {
    pub handler: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl ActionRef {
    #[must_use]
    pub fn new(handler: impl Into<String>) -> Self {
        Self {
            handler: handler.into(),
            payload: None,
        }
    }

    #[must_use]
    pub fn with_payload(handler: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            handler: handler.into(),
            payload: Some(payload),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub hit_region: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_secondary_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_middle_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_double_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_wheel: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_hover_change: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_collapsed: Option<Box<ActionRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_drag: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_key: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_after_press: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeInsets {
    #[must_use]
    pub const fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollAxis {
    #[default]
    Vertical,
    Horizontal,
    Both,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontWeight {
    Thin,
    Light,
    #[default]
    Normal,
    Medium,
    SemiBold,
    Bold,
    ExtraBold,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageAnchor {
    #[default]
    Center,
    Top,
    Bottom,
    Left,
    Right,
    #[serde(alias = "top_left")]
    TopLeft,
    #[serde(alias = "top_right")]
    TopRight,
    #[serde(alias = "bottom_left")]
    BottomLeft,
    #[serde(alias = "bottom_right")]
    BottomRight,
}

impl ImageAnchor {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SpringSpec {
    Preset(String),
    Custom {
        duration: f32,
        #[serde(default)]
        bounce: f32,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitionSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enter_spring: Option<SpringSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_spring: Option<SpringSpec>,
    #[serde(default)]
    pub enter_in_instant: bool,
}

fn default_loop_opacity_low() -> f32 {
    0.5
}

fn default_loop_opacity_high() -> f32 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LoopOpacitySpec {
    pub period: f32,
    #[serde(default = "default_loop_opacity_low")]
    pub low: f32,
    #[serde(default = "default_loop_opacity_high")]
    pub high: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LoopRotateSpec {
    pub period: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffectSequencePreset {
    #[default]
    None,
    Shake,
    Jitter,
    PopUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectSequenceSpec {
    pub preset: EffectSequencePreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amplitude: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxShadowSpec {
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub blur: f32,
    #[serde(default)]
    pub spread: f32,
    pub color: String,
    #[serde(default)]
    pub inset: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearGradientStop {
    pub pos: f32,
    pub color: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearGradientSpec {
    #[serde(default)]
    pub angle_deg: f32,
    pub stops: Vec<LinearGradientStop>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceEffectsRole {
    #[default]
    None,
    Panel,
    Card,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarSlotKind {
    #[default]
    Icon,
    Status,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ButtonVariant {
    #[default]
    Default,
    Primary,
    Ghost,
    Danger,
    Pill,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum IconSource {
    Glyph(String),
    Svg(String),
    Named(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flex: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<EdgeInsets>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<EdgeInsets>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justify: Option<Justify>,
    #[serde(default)]
    pub clip: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corners: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<FontWeight>,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub wrap: bool,
    #[serde(default)]
    pub ellipsize: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_index: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate_deg: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub press_scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion: Option<SpringSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_id: Option<String>,
    #[serde(default)]
    pub matched_in_place: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enter_delay: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_opacity: Option<LoopOpacitySpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_rotate: Option<LoopRotateSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_sequence: Option<EffectSequenceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_fade: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_blur: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient: Option<LinearGradientSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Vec<BoxShadowSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_effects: Option<SurfaceEffectsRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_border: Option<String>,
    #[serde(default)]
    pub raise: bool,
    #[serde(default)]
    pub cache: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeProps {
    #[serde(default)]
    pub style: NodeStyle,
    #[serde(default)]
    pub events: ActionBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliderTick {
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_threshold: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CanvasPoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CanvasOp {
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f32>,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Arc {
        cx: f32,
        cy: f32,
        radius: f32,
        start_angle: f32,
        end_angle: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Polyline {
        points: Vec<CanvasPoint>,
        stroke: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default)]
        closed: bool,
    },
    Polygon {
        points: Vec<CanvasPoint>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_size: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default)]
        align: TextAlign,
    },
    Pixels {
        x: f32,
        y: f32,
        width: u32,
        height: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draw_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draw_height: Option<f32>,
        rgba: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum ViewNode {
    Row {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Col {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Stack {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Spacer {
        #[serde(default)]
        props: NodeProps,
        #[serde(default = "default_flex")]
        flex: f32,
    },
    Scroll {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        axis: ScrollAxis,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Grid {
        #[serde(default)]
        props: NodeProps,
        columns: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row_gap: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        col_gap: Option<f32>,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Box {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },

    BarIconButton {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glyph: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        svg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default)]
        slot: BarSlotKind,
        #[serde(default)]
        active: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opacity: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Text {
        #[serde(default)]
        props: NodeProps,
        text: String,
        #[serde(default)]
        align: TextAlign,
    },
    Icon {
        #[serde(default)]
        props: NodeProps,
        source: IconSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    Marquee {
        #[serde(default)]
        props: NodeProps,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_px_per_sec: Option<f32>,
        #[serde(default)]
        paused: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<f32>,
    },
    Image {
        #[serde(default)]
        props: NodeProps,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f32>,
        #[serde(default)]
        symbolic_tint: bool,
        #[serde(default)]
        fit: ImageFit,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decode_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decode_height: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder_bg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor: Option<ImageAnchor>,
    },
    Dot {
        #[serde(default)]
        props: NodeProps,
        diameter: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_width: Option<f32>,
    },

    Button {
        #[serde(default)]
        props: NodeProps,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_color: Option<String>,
        #[serde(default)]
        variant: ButtonVariant,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        active: bool,
    },
    Toggle {
        #[serde(default)]
        props: NodeProps,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        checked: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    Slider {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        min: f64,
        max: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default)]
        ticks: Vec<SliderTick>,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_commit: Option<ActionRef>,
    },
    Dropdown {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        options: Vec<ChoiceOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    Segmented {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        options: Vec<ChoiceOption>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    TextField {
        #[serde(default)]
        props: NodeProps,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default)]
        secret: bool,
        #[serde(default)]
        autofocus: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_submit: Option<ActionRef>,
    },
    NumberField {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_commit: Option<ActionRef>,
    },
    Progress {
        #[serde(default)]
        props: NodeProps,
        fraction: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tick: Option<f32>,
        #[serde(default)]
        pulsing: bool,
        #[serde(default)]
        striped: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track_color: Option<String>,
    },
    PanelHero {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_font_family: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_size: Option<f32>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<Box<ViewNode>>,
    },
    SectionHeader {
        #[serde(default)]
        props: NodeProps,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<Box<ViewNode>>,
    },
    Separator {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        vertical: bool,
    },
    MenuRow {
        #[serde(default)]
        props: NodeProps,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing_text: Option<String>,
        #[serde(default)]
        checked: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        checkable: bool,
        #[serde(default)]
        has_submenu: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        danger: bool,
    },

    Canvas {
        #[serde(default)]
        props: NodeProps,
        width: f32,
        height: f32,
        #[serde(default)]
        ops: Vec<CanvasOp>,
    },
}

const fn default_flex() -> f32 {
    1.0
}

impl ViewNode {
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

    pub fn from_lua_optional(lua: &Lua, value: Value) -> Result<Option<Self>, LuauError> {
        match value {
            Value::Nil => Ok(None),
            other => Self::from_lua_value(lua, other).map(Some),
        }
    }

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

// Luau -> Rust ViewNode Lowering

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
    remaining_children: Vec<(Value, String)>,
}

enum LoweredStep {
    Leaf(ViewNode),
    Parent(LowerFrame),
}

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
