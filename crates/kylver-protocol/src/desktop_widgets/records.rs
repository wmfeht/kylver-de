// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCapabilities {
    pub feature_bits: u32,
    pub max_widgets: u32,
    pub max_meshes: u32,
    pub max_tracks: u32,
    pub max_payload_bytes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopSceneHeader {
    pub scene_seq: u64,
    pub generation: u64,
    pub resource_epoch: u64,
    pub widget_count: u32,
    pub mesh_count: u32,
    pub track_count: u32,
    pub draw_range_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WireRect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesktopWidgetRecord {
    pub placement_slot: u16,
    pub placement_id_hash: u64,
    pub bounds: WireRect,
    pub z_order: i32,
    pub opacity: f32,
    pub flags: u32,
    pub draw_range_start: u32,
    pub draw_range_len: u32,
    pub clip_depth: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeshPointWire {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopMeshRecord {
    pub widget_slot: u16,
    pub mesh_index: u8,
    pub rows: u8,
    pub cols: u8,
    pub bounds: WireRect,
    pub clip_rect: WireRect,
    pub clip_radius: f32,
    pub opacity: f32,
    pub points: Vec<MeshPointWire>,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackPropertyKind {
    Opacity = 0,
    TranslateX = 1,
    TranslateY = 2,
    ScaleX = 3,
    ScaleY = 4,
    RotateDeg = 5,
    ColorR = 6,
    ColorG = 7,
    ColorB = 8,
    ColorA = 9,
    MeshPoints = 10,
    ArcStartDeg = 11,
    ArcEndDeg = 12,
    TrimStart = 13,
    TrimEnd = 14,
}

impl TrackPropertyKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Opacity),
            1 => Some(Self::TranslateX),
            2 => Some(Self::TranslateY),
            3 => Some(Self::ScaleX),
            4 => Some(Self::ScaleY),
            5 => Some(Self::RotateDeg),
            6 => Some(Self::ColorR),
            7 => Some(Self::ColorG),
            8 => Some(Self::ColorB),
            9 => Some(Self::ColorA),
            10 => Some(Self::MeshPoints),
            11 => Some(Self::ArcStartDeg),
            12 => Some(Self::ArcEndDeg),
            13 => Some(Self::TrimStart),
            14 => Some(Self::TrimEnd),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKindWire {
    Tween = 0,
    Keyframes = 1,
    Loop = 2,
    WallSweep = 3,
}

impl TrackKindWire {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Tween),
            1 => Some(Self::Keyframes),
            2 => Some(Self::Loop),
            3 => Some(Self::WallSweep),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackEasingWire {
    Linear = 0,
    EaseIn = 1,
    EaseOut = 2,
    EaseInOut = 3,
    Spring = 4,
}

impl TrackEasingWire {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Linear),
            1 => Some(Self::EaseIn),
            2 => Some(Self::EaseOut),
            3 => Some(Self::EaseInOut),
            4 => Some(Self::Spring),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackKeyframeWire {
    pub offset: f32,
    pub value: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopTrackRecord {
    pub widget_slot: u16,
    pub node_key_hash: u64,
    pub property_kind: TrackPropertyKind,
    pub track_kind: TrackKindWire,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub easing: TrackEasingWire,
    pub flags: u32,
    pub rest_value: f32,
    pub from_value: f32,
    pub target_value: f32,
    pub keyframes: Vec<TrackKeyframeWire>,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DrawRangeKind {
    RuneRange = 0,
    Mesh = 1,
    GroupPush = 2,
    GroupPop = 3,
}

impl DrawRangeKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::RuneRange),
            1 => Some(Self::Mesh),
            2 => Some(Self::GroupPush),
            3 => Some(Self::GroupPop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesktopDrawRangeRecord {
    pub widget_slot: u16,
    pub kind: DrawRangeKind,
    pub start_index: u32,
    pub count: u32,
    pub opacity: f32,
    pub clip_rect: WireRect,
    pub clip_radius: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopSceneRevision {
    pub header: DesktopSceneHeader,
    pub widgets: Vec<DesktopWidgetRecord>,
    pub meshes: Vec<DesktopMeshRecord>,
    pub tracks: Vec<DesktopTrackRecord>,
    pub draw_ranges: Vec<DesktopDrawRangeRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopVisibilityUpdate {
    pub generation: u64,
    pub widget_slot: u16,
    pub visible: bool,
    pub occluded: bool,
    pub capture_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopFrameSample {
    pub generation: u64,
    pub output_id_hash: u64,
    pub monotonic_ms: u64,
    pub refresh_mhz: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPresentedAck {
    pub scene_seq: u64,
    pub generation: u64,
    pub monotonic_ms: u64,
    pub input_applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopRejectedDiagnostic {
    pub scene_seq: u64,
    pub generation: u64,
    pub record_kind: u8,
    pub record_index: u32,
    pub error_code: u32,
    pub message: String,
}
