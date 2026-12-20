// SPDX-License-Identifier: MIT

//! PipeWire video stream engine and SPA pod/metadata plumbing for `kylver-portal`.
//!
//! Runs a dedicated `pw-screencast` OS thread hosting `pipewire::main_loop::MainLoop`,
//! `pipewire::context::Context`, and `pipewire::core::Core`, controlled asynchronously over
//! [`pipewire::channel::channel`] via [`PwCommand`].
//!
//! Pure stream lifecycle state transitions ([`StreamStateMachine`]), damage-rectangle clamping
//! ([`clamp_damage_rects`]), `SPA_TYPE_OBJECT_Format` / `SPA_PARAM_Buffers` / `SPA_PARAM_Meta`
//! pod serialization, and negotiated format parsing are all 100% safe Rust and unit-tested
//! without requiring a live PipeWire daemon.
//!
//! The only `unsafe` blocks in the entire `kylver-portal` crate are tightly quarantined inside
//! small single-operation FFI helper functions in this module where `pipewire` 0.8 / `libspa` 0.8
//! do not expose safe wrappers for `pw_stream_dequeue_buffer`/`pw_stream_queue_buffer`,
//! `pw_stream_is_driving`/`pw_stream_trigger_process`, mapped `spa_data.data`, and
//! `spa_buffer.metas` (`SPA_META_Header`, `SPA_META_VideoDamage`, `SPA_META_Cursor`).

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    fs::File,
    io::Cursor,
    mem::{align_of, size_of},
    os::{fd::OwnedFd, unix::fs::FileExt},
    ptr::{self, NonNull},
    rc::Rc,
    sync::Mutex,
    thread::{self, JoinHandle},
};

use pipewire::{
    channel as pw_channel,
    context::ContextRc,
    core::CoreRc,
    main_loop::MainLoopRc,
    properties::PropertiesBox,
    spa::{
        buffer::DataType,
        param::{
            ParamType,
            format::{FormatProperties, MediaSubtype, MediaType},
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{
            ChoiceValue, Object, Pod, Property, PropertyFlags, Value, deserialize::PodDeserializer,
            serialize::PodSerializer,
        },
        sys as spa_sys,
        utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes},
    },
    stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState},
    sys as pw_sys,
};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::{
    dmabuf_pool::{
        BufferAllocationKind, DEFAULT_POOL_SLOTS, DRM_FORMAT_MOD_INVALID, DmabufFormatOffer,
        PixelFormat, PoolError, compute_frame_geometry, intersect_modifiers,
    },
    wayland_capture::{CursorMode, CursorState, DamageRect},
};

/// Maximum number of `SPA_META_VideoDamage` rectangles advertised and written per PipeWire frame.
pub const MAX_DAMAGE_RECTS: usize = 16;

/// Required byte alignment advertised in `SPA_PARAM_Buffers` (`SPA_PARAM_BUFFERS_align`).
pub const BUFFER_ALIGN_BYTES: i32 = 16;

/// Maximum cursor bitmap width in pixels reserved in `SPA_META_Cursor`.
pub const CURSOR_MAX_WIDTH: u32 = 128;

/// Maximum cursor bitmap height in pixels reserved in `SPA_META_Cursor`.
pub const CURSOR_MAX_HEIGHT: u32 = 128;

/// PipeWire sentinel node ID returned before a stream has been assigned a real graph node ID.
pub const PW_ID_INVALID: u32 = u32::MAX;

/// PipeWire [`StreamFlags`] used when connecting ScreenCast output streams.
///
/// `DRIVER | MAP_BUFFERS` delegates buffer allocation to PipeWire's built-in SHM (`MemFd` /
/// `MemPtr`) allocator and maps `spa_data[0].data` for zero-FD-churn frame writes. Because
/// PipeWire's built-in allocator cannot allocate `SPA_DATA_DmaBuf` buffers, streams connected with
/// these flags advertise and negotiate SHM/MemFd formats only until explicit GPU DMA-BUF capture
/// and `StreamFlags::ALLOC_BUFFERS` export are wired end-to-end.
pub const STREAM_CONNECT_FLAGS: StreamFlags =
    StreamFlags::from_bits_truncate(StreamFlags::DRIVER.bits() | StreamFlags::MAP_BUFFERS.bits());

/// Returns `true` only when `flags` enable explicit application-side buffer allocation
/// (`ALLOC_BUFFERS` without `MAP_BUFFERS`), which is required before a stream can advertise or
/// negotiate `SPA_DATA_DmaBuf`.
#[must_use]
pub const fn stream_flags_support_dmabuf(flags: StreamFlags) -> bool {
    flags.contains(StreamFlags::ALLOC_BUFFERS) && !flags.contains(StreamFlags::MAP_BUFFERS)
}

/// PipeWire stream capture pacing signal driven by consumer state transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePacing {
    /// Stream is in `StreamState::Streaming`; Wayland capture should actively request frames.
    Active,
    /// Stream is paused, unconnected, errored, or destroyed; capture must pause (`0%` idle GPU).
    Paused,
}

/// Deterministic lifecycle state of a single PipeWire ScreenCast video stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamLifecycle {
    /// Stream object has been created locally and not yet connected.
    Created,
    /// Stream is connecting to the PipeWire daemon.
    Connecting,
    /// Stream is paused with its assigned PipeWire graph `node_id`.
    Paused {
        /// PipeWire node ID published in `ScreenCast.Start` results.
        node_id: u32,
    },
    /// Stream is actively streaming frames to one or more PipeWire consumers.
    Streaming {
        /// PipeWire node ID of the active stream.
        node_id: u32,
    },
    /// Stream entered an error state reported by PipeWire.
    Error {
        /// Human-readable error message from PipeWire.
        message: String,
    },
    /// Stream has been disconnected and destroyed.
    Destroyed,
}

/// Transition output produced by [`StreamStateMachine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleTransition {
    /// Resulting lifecycle state after applying the event.
    pub state: StreamLifecycle,
    /// Newly assigned `node_id` emitted once when the stream first reaches `Paused` (or
    /// `Streaming`) with a valid node ID.
    pub assigned_node_id: Option<u32>,
    /// Capture pacing transition emitted only when active/paused capture pacing actually changes.
    pub pacing_change: Option<CapturePacing>,
}

/// Pure, daemon-free state machine governing a PipeWire stream's lifecycle, `node_id` assignment,
/// and capture pacing.
#[derive(Debug, Clone)]
pub struct StreamStateMachine {
    state: StreamLifecycle,
    reported_node_id: Option<u32>,
    pacing: CapturePacing,
}

impl Default for StreamStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamStateMachine {
    /// Creates a new state machine initialized in [`StreamLifecycle::Created`] and
    /// [`CapturePacing::Paused`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: StreamLifecycle::Created,
            reported_node_id: None,
            pacing: CapturePacing::Paused,
        }
    }

    /// Returns the current [`StreamLifecycle`].
    #[must_use]
    pub const fn state(&self) -> &StreamLifecycle {
        &self.state
    }

    /// Returns the assigned PipeWire node ID once known.
    #[must_use]
    pub const fn node_id(&self) -> Option<u32> {
        self.reported_node_id
    }

    /// Returns the current [`CapturePacing`].
    #[must_use]
    pub const fn pacing(&self) -> CapturePacing {
        self.pacing
    }

    /// Advances the state machine on a PipeWire `state_changed` callback.
    pub fn on_pw_state_changed(
        &mut self,
        new_state: &StreamState,
        raw_node_id: u32,
    ) -> LifecycleTransition {
        if matches!(self.state, StreamLifecycle::Destroyed) {
            return LifecycleTransition {
                state: self.state.clone(),
                assigned_node_id: None,
                pacing_change: None,
            };
        }

        let mut assigned_node_id = None;

        let next_pacing = match new_state {
            StreamState::Connecting => {
                self.state = StreamLifecycle::Connecting;
                CapturePacing::Paused
            }
            StreamState::Unconnected => {
                self.state = StreamLifecycle::Created;
                CapturePacing::Paused
            }
            StreamState::Paused | StreamState::Streaming => {
                let valid_node_id = (raw_node_id != PW_ID_INVALID).then_some(raw_node_id);
                let effective_id = valid_node_id
                    .or(self.reported_node_id)
                    .unwrap_or(PW_ID_INVALID);
                if let Some(id) = valid_node_id
                    && self.reported_node_id.is_none()
                {
                    self.reported_node_id = Some(id);
                    assigned_node_id = Some(id);
                }
                if matches!(new_state, StreamState::Streaming) {
                    self.state = StreamLifecycle::Streaming {
                        node_id: effective_id,
                    };
                    CapturePacing::Active
                } else {
                    self.state = StreamLifecycle::Paused {
                        node_id: effective_id,
                    };
                    CapturePacing::Paused
                }
            }
            StreamState::Error(msg) => {
                self.state = StreamLifecycle::Error {
                    message: msg.clone(),
                };
                CapturePacing::Paused
            }
        };

        let pacing_change = if next_pacing != self.pacing {
            self.pacing = next_pacing;
            Some(next_pacing)
        } else {
            None
        };

        LifecycleTransition {
            state: self.state.clone(),
            assigned_node_id,
            pacing_change,
        }
    }

    /// Transitions the stream to [`StreamLifecycle::Destroyed`] and pauses capture if active.
    pub fn mark_destroyed(&mut self) -> LifecycleTransition {
        self.state = StreamLifecycle::Destroyed;
        let pacing_change = if self.pacing != CapturePacing::Paused {
            self.pacing = CapturePacing::Paused;
            Some(CapturePacing::Paused)
        } else {
            None
        };
        LifecycleTransition {
            state: self.state.clone(),
            assigned_node_id: None,
            pacing_change,
        }
    }
}

/// Configuration describing a PipeWire ScreenCast video stream to create or update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    /// Caller-assigned unique stream identifier.
    pub stream_id: u64,
    /// Short session identifier embedded in `node.name` (`kylver-screencast-<session>-<idx>`).
    pub session_label: String,
    /// Zero-based stream index within the ScreenCast session.
    pub stream_index: usize,
    /// Human-readable target label embedded in `node.description` (`Kylver ScreenCast (<label>)`).
    pub target_label: String,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Maximum frame rate in Hz advertised in `SPA_FORMAT_VIDEO_maxFramerate` (defaults to `60`).
    pub max_refresh_hz: u32,
    /// Portal cursor mode controlling whether `SPA_META_Cursor` is advertised.
    pub cursor_mode: CursorMode,
    /// Optional compositor DMA-BUF offers advertised ahead of SHM fallback.
    pub dmabuf_formats: Vec<DmabufFormatOffer>,
    /// Supported SHM pixel formats (defaults to `[Xrgb8888, Argb8888, Abgr8888]` when empty).
    pub shm_formats: Vec<PixelFormat>,
}

impl StreamConfig {
    /// Builds the standardized PipeWire `node.name` (`kylver-screencast-<session>-<idx>`).
    #[must_use]
    pub fn node_name(&self) -> String {
        format!(
            "kylver-screencast-{}-{}",
            self.session_label, self.stream_index
        )
    }

    /// Builds the standardized PipeWire `node.description` (`Kylver ScreenCast (<target_label>)`).
    #[must_use]
    pub fn node_description(&self) -> String {
        format!("Kylver ScreenCast ({})", self.target_label)
    }

    /// Returns the effective maximum refresh rate in Hz (always `>= 1`).
    #[must_use]
    pub const fn effective_max_refresh_hz(&self) -> u32 {
        if self.max_refresh_hz == 0 {
            60
        } else {
            self.max_refresh_hz
        }
    }
}

/// Builds the PipeWire stream property map required for XDG Desktop Portal ScreenCast nodes.
#[must_use]
pub fn build_stream_properties(cfg: &StreamConfig) -> PropertiesBox {
    let mut props = PropertiesBox::new();
    props.insert("media.type", "Video");
    props.insert("media.category", "Capture");
    props.insert("media.role", "Screen");
    props.insert("node.name", cfg.node_name());
    props.insert("node.description", cfg.node_description());
    props
}

/// Parsed fields extracted from a PipeWire `SPA_TYPE_OBJECT_Format` video pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVideoFormat {
    /// Negotiated pixel format.
    pub format: PixelFormat,
    /// Negotiated frame width in pixels.
    pub width: u32,
    /// Negotiated frame height in pixels.
    pub height: u32,
    /// Negotiated framerate numerator.
    pub framerate_num: u32,
    /// Negotiated framerate denominator.
    pub framerate_denom: u32,
    /// Primary (or fixated) 64-bit DRM format modifier when DMA-BUF was chosen (`None` for SHM).
    pub modifier: Option<u64>,
    /// All intersected 64-bit DRM format modifiers carried on `SPA_FORMAT_VIDEO_modifier`.
    pub modifiers: Vec<u64>,
    /// Whether `SPA_POD_PROP_FLAG_DONT_FIXATE` (or `SPA_VIDEO_FLAG_MODIFIER_FIXATION_REQUIRED`)
    /// requires a follow-up fixated `EnumFormat` update before announcing buffers.
    pub modifier_fixation_required: bool,
}

/// Errors produced by PipeWire stream configuration, pod serialization, or engine lifecycle.
#[derive(Debug, Error)]
pub enum PwError {
    /// Failed to serialize a SPA parameter pod.
    #[error("failed to serialize SPA pod: {0}")]
    PodSerialize(String),
    /// Failed to parse or validate a SPA format pod.
    #[error("failed to parse SPA format pod: {0}")]
    PodParse(String),
    /// Frame geometry or stride validation failed.
    #[error("buffer geometry error: {0}")]
    Pool(#[from] PoolError),
    /// Failed to start or connect the `pw-screencast` PipeWire engine thread.
    #[error("PipeWire engine initialization failed: {0}")]
    EngineInit(String),
    /// Failed to send a command to the `pw-screencast` thread.
    #[error("pw-screencast worker thread is not running")]
    EngineStopped,
}

/// Clamps raw compositor damage rectangles to `[0, frame_width] × [0, frame_height]`, drops empty
/// or out-of-bounds rectangles, and merges any overflow beyond [`MAX_DAMAGE_RECTS`] (`16`) into a
/// single bounding box so 100% of the damaged area is always preserved.
#[must_use]
pub fn clamp_damage_rects(
    rects: &[DamageRect],
    frame_width: u32,
    frame_height: u32,
) -> Vec<DamageRect> {
    if frame_width == 0 || frame_height == 0 {
        return Vec::new();
    }
    let max_x = i64::from(frame_width);
    let max_y = i64::from(frame_height);

    let mut clamped = Vec::with_capacity(rects.len().min(MAX_DAMAGE_RECTS + 1));
    clamped.extend(
        rects
            .iter()
            .filter_map(|rect| clip_damage(rect, max_x, max_y)),
    );
    if clamped.len() > MAX_DAMAGE_RECTS {
        let overflow = clamped.split_off(MAX_DAMAGE_RECTS - 1);
        clamped.extend(damage_bounds(&overflow));
    }
    clamped
}

fn clip_damage(rect: &DamageRect, max_x: i64, max_y: i64) -> Option<DamageRect> {
    if rect.width <= 0 || rect.height <= 0 {
        return None;
    }
    let x0 = i64::from(rect.x).clamp(0, max_x);
    let y0 = i64::from(rect.y).clamp(0, max_y);
    let x1 = i64::from(rect.x)
        .saturating_add(i64::from(rect.width))
        .clamp(0, max_x);
    let y1 = i64::from(rect.y)
        .saturating_add(i64::from(rect.height))
        .clamp(0, max_y);
    damage_from_edges(x0, y0, x1, y1)
}

fn damage_from_edges(x0: i64, y0: i64, x1: i64, y1: i64) -> Option<DamageRect> {
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(DamageRect {
        x: i32::try_from(x0).ok()?,
        y: i32::try_from(y0).ok()?,
        width: i32::try_from(x1 - x0).ok()?,
        height: i32::try_from(y1 - y0).ok()?,
    })
}

fn damage_bounds(overflow: &[DamageRect]) -> Option<DamageRect> {
    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_rx = i64::MIN;
    let mut max_ry = i64::MIN;
    for r in overflow {
        let rx0 = i64::from(r.x);
        let ry0 = i64::from(r.y);
        let rx1 = rx0.saturating_add(i64::from(r.width));
        let ry1 = ry0.saturating_add(i64::from(r.height));
        min_x = min_x.min(rx0);
        min_y = min_y.min(ry0);
        max_rx = max_rx.max(rx1);
        max_ry = max_ry.max(ry1);
    }
    damage_from_edges(min_x, min_y, max_rx, max_ry)
}

/// Computes effective `SPA_META_VideoDamage` rectangles for a valid frame: clamps supplied damage
/// rectangles via [`clamp_damage_rects`], and falls back to full-frame damage
/// `(0, 0, frame_width, frame_height)` when `rects` is empty so consumers never misinterpret an
/// empty damage list as a zero-change frame.
#[must_use]
pub fn effective_damage_rects(
    rects: &[DamageRect],
    frame_width: u32,
    frame_height: u32,
) -> Vec<DamageRect> {
    if rects.is_empty() {
        return damage_from_edges(0, 0, i64::from(frame_width), i64::from(frame_height))
            .into_iter()
            .collect();
    }
    clamp_damage_rects(rects, frame_width, frame_height)
}

fn serialize_pod_object(object: &Object) -> Result<Vec<u8>, PwError> {
    let mut cursor = Cursor::new(Vec::new());
    PodSerializer::serialize(&mut cursor, &Value::Object(object.clone()))
        .map_err(|err| PwError::PodSerialize(err.to_string()))?;
    Ok(cursor.into_inner())
}

fn framerate_properties(max_refresh_hz: u32) -> [Property; 2] {
    let max_hz = max_refresh_hz.max(1);
    let framerate = Property::new(
        FormatProperties::VideoFramerate.as_raw(),
        Value::Fraction(Fraction { num: 0, denom: 1 }),
    );
    let max_framerate = Property::new(
        FormatProperties::VideoMaxFramerate.as_raw(),
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Fraction {
                    num: max_hz,
                    denom: 1,
                },
                min: Fraction { num: 1, denom: 1 },
                max: Fraction {
                    num: max_hz,
                    denom: 1,
                },
            },
        ))),
    );
    [framerate, max_framerate]
}

struct VideoOffer {
    size: Rectangle,
    fr_props: [Property; 2],
}

impl VideoOffer {
    fn dmabuf(
        &self,
        spa_fmt: VideoFormat,
        modifiers: &[u64],
        allow_dont_fixate: bool,
    ) -> Result<Vec<u8>, PwError> {
        let mod_values: Vec<i64> = if modifiers.is_empty() {
            vec![DRM_FORMAT_MOD_INVALID as i64]
        } else {
            modifiers.iter().map(|&m| m as i64).collect()
        };

        let mut modifier_flags = PropertyFlags::MANDATORY;
        if allow_dont_fixate && mod_values.len() > 1 {
            modifier_flags |=
                PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
        }

        let modifier_value = if mod_values.len() == 1 {
            Value::Long(mod_values[0])
        } else {
            Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: mod_values[0],
                    alternatives: mod_values,
                },
            )))
        };

        let obj = Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties: vec![
                Property::new(
                    FormatProperties::MediaType.as_raw(),
                    Value::Id(Id(MediaType::Video.as_raw())),
                ),
                Property::new(
                    FormatProperties::MediaSubtype.as_raw(),
                    Value::Id(Id(MediaSubtype::Raw.as_raw())),
                ),
                Property::new(
                    FormatProperties::VideoFormat.as_raw(),
                    Value::Id(Id(spa_fmt.as_raw())),
                ),
                Property {
                    key: FormatProperties::VideoModifier.as_raw(),
                    flags: modifier_flags,
                    value: modifier_value,
                },
                Property::new(
                    FormatProperties::VideoSize.as_raw(),
                    Value::Rectangle(self.size),
                ),
                self.fr_props[0].clone(),
                self.fr_props[1].clone(),
            ],
        };
        serialize_pod_object(&obj)
    }

    fn shm(&self, shm_formats_cfg: &[PixelFormat]) -> Result<Vec<u8>, PwError> {
        let shm_formats: Vec<VideoFormat> = if shm_formats_cfg.is_empty() {
            vec![VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBA]
        } else {
            let mut unique = Vec::new();
            for &fmt in shm_formats_cfg {
                let spa_fmt = fmt.to_spa_video_format();
                if !unique.contains(&spa_fmt) {
                    unique.push(spa_fmt);
                }
            }
            unique
        };

        let format_value = if shm_formats.len() == 1 {
            Value::Id(Id(shm_formats[0].as_raw()))
        } else {
            Value::Choice(ChoiceValue::Id(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: Id(shm_formats[0].as_raw()),
                    alternatives: shm_formats.iter().map(|f| Id(f.as_raw())).collect(),
                },
            )))
        };

        let shm_obj = Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties: vec![
                Property::new(
                    FormatProperties::MediaType.as_raw(),
                    Value::Id(Id(MediaType::Video.as_raw())),
                ),
                Property::new(
                    FormatProperties::MediaSubtype.as_raw(),
                    Value::Id(Id(MediaSubtype::Raw.as_raw())),
                ),
                Property::new(FormatProperties::VideoFormat.as_raw(), format_value),
                Property::new(
                    FormatProperties::VideoSize.as_raw(),
                    Value::Rectangle(self.size),
                ),
                Property::new(
                    FormatProperties::VideoColorRange.as_raw(),
                    Value::Id(Id(spa_sys::SPA_VIDEO_COLOR_RANGE_0_255)),
                ),
                Property::new(
                    FormatProperties::VideoTransferFunction.as_raw(),
                    Value::Id(Id(spa_sys::SPA_VIDEO_TRANSFER_SRGB)),
                ),
                Property::new(
                    FormatProperties::VideoColorPrimaries.as_raw(),
                    Value::Id(Id(spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709)),
                ),
                self.fr_props[0].clone(),
                self.fr_props[1].clone(),
            ],
        };
        serialize_pod_object(&shm_obj)
    }
}

/// Builds serialized `SPA_TYPE_OBJECT_Format` (`ParamType::EnumFormat`) pods for a ScreenCast
/// stream:
///
/// 1. Preferred DMA-BUF format pods (one per supported [`DmabufFormatOffer`]) carrying
///    `SPA_FORMAT_VIDEO_modifier` with `SPA_POD_PROP_FLAG_MANDATORY` (and
///    `SPA_POD_PROP_FLAG_DONT_FIXATE` only when advertising multiple candidate modifiers).
///    Callers should populate [`StreamConfig::dmabuf_formats`] only when DMA-BUF capture buffers
///    will actually be produced by the stream.
/// 2. An SHM (`SPA_DATA_MemFd` / `SPA_DATA_MemPtr`) fallback format pod advertising `BGRx`,
///    `BGRA`, and `RGBA` without `SPA_FORMAT_VIDEO_modifier`, with optional (non-mandatory)
///    full-range BT.709 / sRGB colorimetry hints.
pub fn build_video_format_pods(cfg: &StreamConfig) -> Result<Vec<Vec<u8>>, PwError> {
    if cfg.width == 0 || cfg.height == 0 {
        return Err(PwError::Pool(PoolError::InvalidGeometry {
            width: cfg.width,
            height: cfg.height,
            reason: "video format pod dimensions must be non-zero",
        }));
    }

    let size = Rectangle {
        width: cfg.width,
        height: cfg.height,
    };
    let video = VideoOffer {
        size,
        fr_props: framerate_properties(cfg.effective_max_refresh_hz()),
    };
    let mut pods = Vec::new();

    for offer in &cfg.dmabuf_formats {
        let Some(pixel_fmt) = PixelFormat::from_fourcc(offer.fourcc) else {
            continue;
        };
        let spa_fmt = pixel_fmt.to_spa_video_format();
        pods.push(video.dmabuf(spa_fmt, &offer.modifiers, true)?);
    }

    pods.push(video.shm(&cfg.shm_formats)?);
    Ok(pods)
}

/// Builds the serialized `SPA_TYPE_OBJECT_Format` (`ParamType::EnumFormat`) pods advertised by
/// [`PwStreamEngine`] streams connected with [`STREAM_CONNECT_FLAGS`].
///
/// When [`stream_flags_support_dmabuf`] is `false` (the `DRIVER | MAP_BUFFERS` SHM allocator
/// path), modifier-bearing [`StreamConfig::dmabuf_formats`] entries are omitted so PipeWire
/// consumers negotiate `MemFd`/`MemPtr` SHM formats rather than DMA-BUF formats that PipeWire's
/// built-in allocator cannot allocate.
pub fn build_stream_format_pods(cfg: &StreamConfig) -> Result<Vec<Vec<u8>>, PwError> {
    if stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
        return build_video_format_pods(cfg);
    }
    let mut shm_only = cfg.clone();
    shm_only.dmabuf_formats.clear();
    build_video_format_pods(&shm_only)
}

/// Action returned by [`resolve_format_negotiation`] for a PipeWire `param_changed(Format)` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatNegotiationAction {
    /// Two-step modifier negotiation requires re-advertising `EnumFormat` pods via
    /// `pw_stream_update_params` before announcing `ParamBuffers`.
    UpdateEnumFormat {
        /// Fixated DRM modifier when DMA-BUF is supported, or `None` when falling back to SHM.
        chosen_modifier: Option<u64>,
        /// Serialized `ParamType::EnumFormat` pods to pass to `pw_stream_update_params`.
        format_pods: Vec<Vec<u8>>,
    },
    /// Format negotiation settled; announce `ParamBuffers` + `ParamMeta` pods and notify the
    /// capture backend.
    AnnounceBuffers {
        /// Settled buffer allocation kind consistent with the stream's [`StreamFlags`].
        allocation: BufferAllocationKind,
        /// Serialized `ParamType::Buffers` and `ParamType::Meta` pods to pass to
        /// `pw_stream_update_params`.
        param_pods: Vec<Vec<u8>>,
    },
}

/// Resolves a parsed `SPA_PARAM_Format` pod against `cfg` and `stream_flags`.
///
/// Guarantees that streams connected with `MAP_BUFFERS` (where [`stream_flags_support_dmabuf`] is
/// `false`) never fixate a DMA-BUF modifier and never request `SPA_DATA_DmaBuf` in
/// `SPA_PARAM_Buffers`, even defensively if a consumer offers a modifier-bearing format pod.
pub fn resolve_format_negotiation(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    stream_flags: StreamFlags,
    slot_count: i32,
) -> Result<FormatNegotiationAction, PwError> {
    let allow_dmabuf = stream_flags_support_dmabuf(stream_flags);

    if parsed.modifier_fixation_required {
        return fixate_offer(cfg, parsed, allow_dmabuf);
    }

    let (is_dmabuf, allocation) = match parsed.modifier {
        Some(modifier) if allow_dmabuf => (true, BufferAllocationKind::Dmabuf { modifier }),
        _ => (false, BufferAllocationKind::MemFd),
    };

    let mut param_pods = Vec::new();
    param_pods.push(build_param_buffers_pod(
        parsed.width,
        parsed.height,
        parsed.format,
        is_dmabuf,
        slot_count,
    )?);
    param_pods.extend(build_param_meta_pods(cfg.cursor_mode)?);

    Ok(FormatNegotiationAction::AnnounceBuffers {
        allocation,
        param_pods,
    })
}

fn fixate_offer(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    allow_dmabuf: bool,
) -> Result<FormatNegotiationAction, PwError> {
    if allow_dmabuf {
        let (chosen_modifier, format_pods) = build_fixated_format_pods(cfg, parsed)?;
        return Ok(FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier,
            format_pods,
        });
    }
    if parsed.width == 0 || parsed.height == 0 {
        return Err(PwError::Pool(PoolError::InvalidGeometry {
            width: parsed.width,
            height: parsed.height,
            reason: "fixated format dimensions must be non-zero",
        }));
    }
    let size = Rectangle {
        width: parsed.width,
        height: parsed.height,
    };
    let video = VideoOffer {
        size,
        fr_props: framerate_properties(cfg.effective_max_refresh_hz()),
    };
    let shm_pod = video.shm(&cfg.shm_formats)?;
    Ok(FormatNegotiationAction::UpdateEnumFormat {
        chosen_modifier: None,
        format_pods: vec![shm_pod],
    })
}

/// Builds step-2 fixated `SPA_TYPE_OBJECT_Format` (`ParamType::EnumFormat`) pods after PipeWire
/// delivers an unfixated (`SPA_POD_PROP_FLAG_DONT_FIXATE`) format in `param_changed`.
///
/// Intersects `negotiated.modifiers` against `cfg.dmabuf_formats` for `negotiated.format`; if a
/// compatible modifier exists, returns `(Some(chosen_modifier), [fixated_dmabuf_pod, shm_pod])`
/// with `DONT_FIXATE` omitted on the fixated pod. Otherwise returns `(None, [shm_pod])` so
/// PipeWire cleanly falls back to SHM.
pub fn build_fixated_format_pods(
    cfg: &StreamConfig,
    negotiated: &ParsedVideoFormat,
) -> Result<(Option<u64>, Vec<Vec<u8>>), PwError> {
    if negotiated.width == 0 || negotiated.height == 0 {
        return Err(PwError::Pool(PoolError::InvalidGeometry {
            width: negotiated.width,
            height: negotiated.height,
            reason: "fixated format dimensions must be non-zero",
        }));
    }

    let size = Rectangle {
        width: negotiated.width,
        height: negotiated.height,
    };
    let video = VideoOffer {
        size,
        fr_props: framerate_properties(cfg.effective_max_refresh_hz()),
    };
    let fourcc = negotiated.format.to_fourcc();

    let chosen_modifier = cfg
        .dmabuf_formats
        .iter()
        .find(|offer| offer.fourcc == fourcc)
        .and_then(|offer| {
            intersect_modifiers(&offer.modifiers, &negotiated.modifiers)
                .into_iter()
                .next()
        });

    let mut pods = Vec::with_capacity(2);
    if let Some(modifier) = chosen_modifier {
        pods.push(video.dmabuf(negotiated.format.to_spa_video_format(), &[modifier], false)?);
    }
    pods.push(video.shm(&cfg.shm_formats)?);

    Ok((chosen_modifier, pods))
}

mod parse;
pub use parse::parse_video_format_pod;

/// Builds a `SPA_TYPE_OBJECT_ParamBuffers` (`ParamType::Buffers`) pod for `param_changed`.
pub fn build_param_buffers_pod(
    width: u32,
    height: u32,
    format: PixelFormat,
    is_dmabuf: bool,
    slot_count: i32,
) -> Result<Vec<u8>, PwError> {
    let geom = compute_frame_geometry(width, height, format)?;
    let default_buffers = slot_count.clamp(2, 8);
    let data_type_mask: i32 = if is_dmabuf {
        1_i32 << DataType::DmaBuf.as_raw()
    } else {
        (1_i32 << DataType::MemFd.as_raw()) | (1_i32 << DataType::MemPtr.as_raw())
    };

    let obj = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: default_buffers,
                        min: 2,
                        max: 8,
                    },
                ))),
            ),
            Property::new(spa_sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_size,
                Value::Int(geom.byte_size_i32()),
            ),
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_stride,
                Value::Int(geom.stride_i32()),
            ),
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_align,
                Value::Int(BUFFER_ALIGN_BYTES),
            ),
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_dataType,
                Value::Int(data_type_mask),
            ),
        ],
    };

    serialize_pod_object(&obj)
}

/// Builds `SPA_TYPE_OBJECT_ParamMeta` (`ParamType::Meta`) pods advertising `SPA_META_Header`,
/// `SPA_META_VideoDamage` (up to 16 rects), and — when `cursor_mode == CursorMode::Metadata` —
/// `SPA_META_Cursor`.
pub fn build_param_meta_pods(cursor_mode: CursorMode) -> Result<Vec<Vec<u8>>, PwError> {
    let mut pods = Vec::with_capacity(3);

    let header_size = i32::try_from(size_of::<spa_sys::spa_meta_header>()).unwrap_or(32);
    let header_obj = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa_sys::SPA_PARAM_META_type,
                Value::Id(Id(spa_sys::SPA_META_Header)),
            ),
            Property::new(spa_sys::SPA_PARAM_META_size, Value::Int(header_size)),
        ],
    };
    pods.push(serialize_pod_object(&header_obj)?);

    let single_region = i32::try_from(size_of::<spa_sys::spa_meta_region>()).unwrap_or(16);
    let max_regions = single_region.saturating_mul(i32::try_from(MAX_DAMAGE_RECTS).unwrap_or(16));
    let damage_obj = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa_sys::SPA_PARAM_META_type,
                Value::Id(Id(spa_sys::SPA_META_VideoDamage)),
            ),
            Property::new(
                spa_sys::SPA_PARAM_META_size,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: max_regions,
                        min: single_region,
                        max: max_regions,
                    },
                ))),
            ),
        ],
    };
    pods.push(serialize_pod_object(&damage_obj)?);

    if cursor_mode == CursorMode::Metadata {
        let cursor_bytes = size_of::<spa_sys::spa_meta_cursor>()
            .saturating_add(size_of::<spa_sys::spa_meta_bitmap>())
            .saturating_add(
                (CURSOR_MAX_WIDTH as usize)
                    .saturating_mul(CURSOR_MAX_HEIGHT as usize)
                    .saturating_mul(4),
            );
        let cursor_size = i32::try_from(cursor_bytes).unwrap_or(i32::MAX);
        let cursor_obj = Object {
            type_: SpaTypes::ObjectParamMeta.as_raw(),
            id: ParamType::Meta.as_raw(),
            properties: vec![
                Property::new(
                    spa_sys::SPA_PARAM_META_type,
                    Value::Id(Id(spa_sys::SPA_META_Cursor)),
                ),
                Property::new(spa_sys::SPA_PARAM_META_size, Value::Int(cursor_size)),
            ],
        };
        pods.push(serialize_pod_object(&cursor_obj)?);
    }

    Ok(pods)
}

/// Frame memory payload delivered to [`PwCommand::PushFrame`].
#[derive(Debug)]
pub enum PwFramePayload {
    /// Zero-copy `memfd` file descriptor exported as `SPA_DATA_MemFd` (or read on demand when
    /// PipeWire negotiated `SPA_DATA_MemPtr`).
    MemFd {
        /// `CLOEXEC` `memfd` file descriptor.
        fd: OwnedFd,
        /// Valid frame size in bytes.
        byte_size: usize,
    },
    /// Zero-copy DMA-BUF prime file descriptor exported as `SPA_DATA_DmaBuf`.
    DmaBuf {
        /// Prime DMA-BUF file descriptor (`CLOEXEC`).
        fd: OwnedFd,
        /// Plane 0 byte offset within the DMA-BUF.
        offset: u32,
        /// Plane 0 size in bytes.
        byte_size: usize,
    },
    /// CPU-owned packed pixel bytes copied directly into a `SPA_DATA_MemPtr` buffer.
    Pixels(Vec<u8>),
}

/// Complete captured video frame submitted to the PipeWire stream engine.
#[derive(Debug)]
pub struct PwVideoFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Row stride in bytes.
    pub stride: u32,
    /// Pixel format of the frame memory.
    pub format: PixelFormat,
    /// Backing pixel payload (`MemFd`, `DmaBuf`, or CPU `Pixels`).
    pub payload: PwFramePayload,
    /// Capture buffer pool generation counter for slot-release tracking.
    pub pool_generation: u64,
    /// Capture buffer slot index to release once PipeWire recycles the buffer.
    pub slot_index: usize,
    /// Monotonic presentation timestamp in nanoseconds (`SPA_META_Header::pts`).
    pub pts_ns: i64,
    /// Damage rectangles reported by the compositor (clamped to `<= 16` before writing).
    pub damage: Vec<DamageRect>,
    /// Optional cursor metadata snapshot written to `SPA_META_Cursor` when enabled.
    pub cursor: Option<CursorState>,
}

/// Typed control commands sent to the `pw-screencast` PipeWire thread over
/// [`pipewire::channel::channel`].
#[derive(Debug)]
pub enum PwCommand {
    /// Creates and connects a new PipeWire ScreenCast video stream.
    CreateStream {
        /// Initial stream configuration and advertised formats.
        config: StreamConfig,
        /// Channel receiving `node_id`, pacing, format negotiation, and slot release events.
        event_tx: mpsc::UnboundedSender<PwStreamEvent>,
    },
    /// Re-advertises updated `EnumFormat` pods (e.g. after monitor/window resize).
    UpdateParams {
        /// Stream identifier to update.
        stream_id: u64,
        /// Updated stream configuration.
        config: StreamConfig,
    },
    /// Dequeues a PipeWire buffer, populates plane/metadata fields, and queues the frame.
    PushFrame {
        /// Target stream identifier.
        stream_id: u64,
        /// Captured frame payload and metadata.
        frame: PwVideoFrame,
    },
    /// Disconnects and destroys an active stream, releasing all in-flight FDs and slots.
    DestroyStream {
        /// Stream identifier to destroy.
        stream_id: u64,
    },
    /// Destroys all streams and exits the `pw-screencast` main loop cleanly.
    Shutdown,
}

/// Asynchronous events emitted by the `pw-screencast` engine back to the portal controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PwStreamEvent {
    /// Emitted once when the stream reaches `StreamState::Paused` and receives its graph `node_id`.
    NodeIdAssigned {
        /// Stream identifier.
        stream_id: u64,
        /// Assigned PipeWire node ID.
        node_id: u32,
    },
    /// Emitted whenever capture pacing toggles between [`CapturePacing::Active`] and
    /// [`CapturePacing::Paused`].
    PacingChanged {
        /// Stream identifier.
        stream_id: u64,
        /// New capture pacing state.
        pacing: CapturePacing,
    },
    /// Emitted when `param_changed(SPA_PARAM_Format)` settles on a concrete format and transport.
    FormatNegotiated {
        /// Stream identifier.
        stream_id: u64,
        /// Parsed negotiated format.
        format: ParsedVideoFormat,
        /// Negotiated buffer allocation kind (`Dmabuf` or `MemFd`).
        allocation: BufferAllocationKind,
    },
    /// Emitted when PipeWire recycles a buffer slot so the capture pool can return it to `Free`.
    FrameConsumed {
        /// Stream identifier.
        stream_id: u64,
        /// Pool generation counter from [`PwVideoFrame::pool_generation`].
        pool_generation: u64,
        /// Slot index from [`PwVideoFrame::slot_index`].
        slot_index: usize,
    },
    /// Emitted when PipeWire reports a stream error.
    Error {
        /// Stream identifier.
        stream_id: u64,
        /// Error message from PipeWire.
        message: String,
    },
    /// Emitted after the stream has been destroyed and all resources released.
    Destroyed {
        /// Stream identifier.
        stream_id: u64,
    },
}

/// Thread-safe handle to the dedicated `pw-screencast` PipeWire video stream engine thread.
pub struct PwStreamEngine {
    cmd_tx: pw_channel::Sender<PwCommand>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for PwStreamEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PwStreamEngine").finish_non_exhaustive()
    }
}

impl PwStreamEngine {
    /// Initializes `libpipewire` and spawns the dedicated `pw-screencast` OS thread hosting
    /// `MainLoop`, `Context`, and `Core`.
    pub fn start() -> Result<Self, PwError> {
        pipewire::init();
        let (cmd_tx, cmd_rx) = pw_channel::channel::<PwCommand>();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), PwError>>(1);

        let handle = thread::Builder::new()
            .name("pw-screencast".to_owned())
            .spawn(move || {
                run_pw_thread(cmd_rx, ready_tx);
            })
            .map_err(|err| PwError::EngineInit(err.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                cmd_tx,
                worker: Mutex::new(Some(handle)),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(PwError::EngineStopped)
            }
        }
    }

    /// Sends a typed [`PwCommand`] to the `pw-screencast` thread.
    pub fn send(&self, cmd: PwCommand) -> Result<(), PwError> {
        self.cmd_tx.send(cmd).map_err(|_| PwError::EngineStopped)
    }

    /// Signals the `pw-screencast` thread to destroy all streams and join cleanly.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(PwCommand::Shutdown);
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for PwStreamEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct SharedStreamState {
    stream_id: u64,
    config: StreamConfig,
    lifecycle: StreamStateMachine,
    negotiated: Option<ParsedVideoFormat>,
    seq: u64,
    event_tx: mpsc::UnboundedSender<PwStreamEvent>,
}

struct ActivePwStream {
    stream: StreamRc,
    _listener: StreamListener<ListenerState>,
    shared: ListenerState,
}

impl ActivePwStream {
    fn destroy(self) {
        let _ = self.stream.disconnect();
        let mut shared = self.shared.borrow_mut();
        shared.negotiated = None;
        let transition = shared.lifecycle.mark_destroyed();
        if let Some(pacing) = transition.pacing_change {
            let _ = shared.event_tx.send(PwStreamEvent::PacingChanged {
                stream_id: shared.stream_id,
                pacing,
            });
        }
        let _ = shared.event_tx.send(PwStreamEvent::Destroyed {
            stream_id: shared.stream_id,
        });
    }
}

fn run_pw_thread(
    cmd_rx: pw_channel::Receiver<PwCommand>,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), PwError>>,
) {
    let mainloop = match MainLoopRc::new(None) {
        Ok(ml) => ml,
        Err(err) => {
            let _ = ready_tx.send(Err(PwError::EngineInit(err.to_string())));
            return;
        }
    };
    let context = match ContextRc::new(&mainloop, None) {
        Ok(ctx) => ctx,
        Err(err) => {
            let _ = ready_tx.send(Err(PwError::EngineInit(err.to_string())));
            return;
        }
    };
    let core = match context.connect_rc(None) {
        Ok(core) => core,
        Err(err) => {
            let _ = ready_tx.send(Err(PwError::EngineInit(err.to_string())));
            return;
        }
    };

    let streams: Rc<RefCell<HashMap<u64, ActivePwStream>>> = Rc::new(RefCell::new(HashMap::new()));
    let ml_quit = mainloop.clone();
    let streams_for_cb = Rc::clone(&streams);

    let _attached = cmd_rx.attach(mainloop.loop_(), move |cmd| match cmd {
        PwCommand::CreateStream { config, event_tx } => {
            handle_create_stream(&core, &mut streams_for_cb.borrow_mut(), config, event_tx);
        }
        PwCommand::UpdateParams { stream_id, config } => {
            handle_update_params(&mut streams_for_cb.borrow_mut(), stream_id, config);
        }
        PwCommand::PushFrame { stream_id, frame } => {
            handle_push_frame(&mut streams_for_cb.borrow_mut(), stream_id, frame);
        }
        PwCommand::DestroyStream { stream_id } => {
            if let Some(active) = streams_for_cb.borrow_mut().remove(&stream_id) {
                active.destroy();
            }
        }
        PwCommand::Shutdown => {
            let drained: Vec<ActivePwStream> = streams_for_cb
                .borrow_mut()
                .drain()
                .map(|(_, s)| s)
                .collect();
            for active in drained {
                active.destroy();
            }
            ml_quit.quit();
        }
    });

    let _ = ready_tx.send(Ok(()));
    mainloop.run();
}

fn handle_create_stream(
    core: &CoreRc,
    streams: &mut HashMap<u64, ActivePwStream>,
    config: StreamConfig,
    event_tx: mpsc::UnboundedSender<PwStreamEvent>,
) {
    let stream_id = config.stream_id;
    if let Some(existing) = streams.remove(&stream_id) {
        existing.destroy();
    }

    let props = build_stream_properties(&config);
    let stream = match StreamRc::new(core.clone(), &config.node_name(), props) {
        Ok(s) => s,
        Err(err) => {
            let _ = event_tx.send(PwStreamEvent::Error {
                stream_id,
                message: format!("pw_stream_new failed: {err}"),
            });
            return;
        }
    };

    let mut config = config;
    if !stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
        config.dmabuf_formats.clear();
    }

    let format_pods = match build_stream_format_pods(&config) {
        Ok(pods) => pods,
        Err(err) => {
            let _ = event_tx.send(PwStreamEvent::Error {
                stream_id,
                message: err.to_string(),
            });
            return;
        }
    };

    let shared = Rc::new(RefCell::new(SharedStreamState::new(
        config,
        event_tx.clone(),
    )));
    let listener = match register_listener(&stream, &shared) {
        Ok(l) => l,
        Err(err) => {
            let _ = event_tx.send(PwStreamEvent::Error {
                stream_id,
                message: format!("pw_stream listener register failed: {err}"),
            });
            return;
        }
    };

    let mut pod_refs: Vec<&Pod> = format_pods
        .iter()
        .filter_map(|bytes| Pod::from_bytes(bytes))
        .collect();
    // Connect with DRIVER | MAP_BUFFERS so PipeWire allocates SHM/MemFd/MemPtr buffers, shares
    // each buffer's constant FD once with consumers during negotiation, and maps `spa_data.data`
    // for zero-FD-churn population.
    if let Err(err) = stream.connect(Direction::Output, None, STREAM_CONNECT_FLAGS, &mut pod_refs) {
        let _ = event_tx.send(PwStreamEvent::Error {
            stream_id,
            message: format!("pw_stream_connect failed: {err}"),
        });
        return;
    }

    streams.insert(
        stream_id,
        ActivePwStream {
            stream,
            _listener: listener,
            shared,
        },
    );
}

type ListenerState = Rc<RefCell<SharedStreamState>>;

impl SharedStreamState {
    fn new(config: StreamConfig, event_tx: mpsc::UnboundedSender<PwStreamEvent>) -> Self {
        Self {
            stream_id: config.stream_id,
            config,
            lifecycle: StreamStateMachine::new(),
            negotiated: None,
            seq: 0,
            event_tx,
        }
    }
}

fn register_listener(
    stream: &Stream,
    shared: &ListenerState,
) -> Result<StreamListener<ListenerState>, pipewire::Error> {
    stream
        .add_local_listener_with_user_data(Rc::clone(shared))
        .state_changed(state_changed)
        .param_changed(param_changed)
        .register()
}

fn state_changed(
    stream_ref: &Stream,
    user_data: &mut ListenerState,
    _old: StreamState,
    new_state: StreamState,
) {
    let mut st = user_data.borrow_mut();
    let node_id = stream_ref.node_id();
    let transition = st.lifecycle.on_pw_state_changed(&new_state, node_id);
    if let Some(assigned) = transition.assigned_node_id {
        let _ = st.event_tx.send(PwStreamEvent::NodeIdAssigned {
            stream_id: st.stream_id,
            node_id: assigned,
        });
    }
    if let Some(pacing) = transition.pacing_change {
        let _ = st.event_tx.send(PwStreamEvent::PacingChanged {
            stream_id: st.stream_id,
            pacing,
        });
    }
    if let StreamState::Error(msg) = new_state {
        let _ = st.event_tx.send(PwStreamEvent::Error {
            stream_id: st.stream_id,
            message: msg,
        });
    }
}

fn param_changed(
    stream_ref: &Stream,
    user_data: &mut ListenerState,
    id: u32,
    maybe_pod: Option<&Pod>,
) {
    if id != ParamType::Format.as_raw() {
        return;
    }
    let Some(pod) = maybe_pod else {
        user_data.borrow_mut().negotiated = None;
        return;
    };
    let parsed = match parse_video_format_pod(pod) {
        Ok(p) => p,
        Err(err) => {
            debug!(error = %err, "ignoring unparseable SPA_PARAM_Format pod");
            return;
        }
    };

    let (cfg_snapshot, stream_id, event_tx) = {
        let st = user_data.borrow();
        (st.config.clone(), st.stream_id, st.event_tx.clone())
    };

    let Some(action) = negotiate(&cfg_snapshot, &parsed, stream_id) else {
        return;
    };

    // PipeWire may call back synchronously. No RefCell borrow crosses update_params.
    match action {
        FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier,
            format_pods,
        } => {
            if let Err(err) = update_negotiated_params(stream_ref, &format_pods) {
                warn!(
                    stream_id,
                    ?chosen_modifier,
                    error = %err,
                    "pw_stream_update_params failed during modifier fixation"
                );
            }
        }
        FormatNegotiationAction::AnnounceBuffers {
            allocation,
            param_pods,
        } => {
            user_data.borrow_mut().negotiated = Some(parsed.clone());
            if let Err(err) = update_negotiated_params(stream_ref, &param_pods) {
                warn!(stream_id, error = %err, "pw_stream_update_params failed");
            }

            let _ = event_tx.send(PwStreamEvent::FormatNegotiated {
                stream_id,
                format: parsed,
                allocation,
            });
        }
    }
}

fn update_negotiated_params(stream: &Stream, pods: &[Vec<u8>]) -> Result<(), pipewire::Error> {
    let mut pod_refs: Vec<&Pod> = pods
        .iter()
        .filter_map(|bytes| Pod::from_bytes(bytes))
        .collect();
    if pod_refs.is_empty() {
        return Ok(());
    }
    stream.update_params(&mut pod_refs)
}

fn negotiate(
    cfg_snapshot: &StreamConfig,
    parsed: &ParsedVideoFormat,
    stream_id: u64,
) -> Option<FormatNegotiationAction> {
    if parsed.modifier.is_some() && !stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
        warn!(
            stream_id,
            modifier = ?parsed.modifier,
            "client negotiated modifier-bearing format on MAP_BUFFERS SHM stream; enforcing MemFd/MemPtr buffer params"
        );
    }

    let default_slots = i32::try_from(DEFAULT_POOL_SLOTS).unwrap_or(3);
    let action =
        match resolve_format_negotiation(cfg_snapshot, parsed, STREAM_CONNECT_FLAGS, default_slots)
        {
            Ok(action) => action,
            Err(err) => {
                warn!(
                    stream_id,
                    error = %err,
                    "failed to resolve negotiated PipeWire format parameters"
                );
                return None;
            }
        };
    Some(action)
}

fn handle_update_params(
    streams: &mut HashMap<u64, ActivePwStream>,
    stream_id: u64,
    mut config: StreamConfig,
) {
    let Some(active) = streams.get(&stream_id) else {
        return;
    };
    if !stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
        config.dmabuf_formats.clear();
    }
    let format_pods = match build_stream_format_pods(&config) {
        Ok(pods) => pods,
        Err(err) => {
            warn!(stream_id, error = %err, "failed to rebuild format pods on UpdateParams");
            return;
        }
    };
    active.shared.borrow_mut().config = config;
    let mut pod_refs: Vec<&Pod> = format_pods
        .iter()
        .filter_map(|bytes| Pod::from_bytes(bytes))
        .collect();
    if let Err(err) = active.stream.update_params(&mut pod_refs) {
        warn!(stream_id, error = %err, "pw_stream_update_params failed on resize");
    }
}

fn extract_frame_bytes(payload: &PwFramePayload) -> Option<Vec<u8>> {
    match payload {
        PwFramePayload::MemFd { fd, byte_size } => {
            let dup = fd.try_clone().ok()?;
            let file = File::from(dup);
            let mut bytes = vec![0_u8; *byte_size];
            file.read_exact_at(&mut bytes, 0).ok()?;
            Some(bytes)
        }
        PwFramePayload::Pixels(bytes) => Some(bytes.clone()),
        PwFramePayload::DmaBuf { .. } => {
            // DMA-BUF buffers cannot be populated via MAP_BUFFERS CPU copy; callers should only
            // advertise DMA-BUF formats when a GPU allocator + ALLOC_BUFFERS buffer hook is wired.
            None
        }
    }
}

fn handle_push_frame(
    streams: &mut HashMap<u64, ActivePwStream>,
    stream_id: u64,
    frame: PwVideoFrame,
) {
    let Some(active) = streams.get(&stream_id) else {
        return;
    };

    let Some(mut pw_buf) = ffi::DequeuedBuffer::dequeue(&active.stream) else {
        // No buffer available from PipeWire; immediately release the capture slot so capture does
        // not stall.
        let shared = active.shared.borrow();
        let _ = shared.event_tx.send(PwStreamEvent::FrameConsumed {
            stream_id,
            pool_generation: frame.pool_generation,
            slot_index: frame.slot_index,
        });
        return;
    };

    let seq = {
        let mut shared = active.shared.borrow_mut();
        shared.seq = shared.seq.saturating_add(1);
        shared.seq
    };

    let stride_i32 = i32::try_from(frame.stride).unwrap_or(i32::MAX);
    let populated = extract_frame_bytes(&frame.payload)
        .is_some_and(|bytes| pw_buf.populate_primary_plane_from_bytes(&bytes, stride_i32));

    if populated {
        let damage = effective_damage_rects(&frame.damage, frame.width, frame.height);
        pw_buf.write_metas(&frame, seq, &damage);
    } else {
        pw_buf.mark_primary_plane_corrupted();
    }

    pw_buf.queue();

    // Pixels were copied into PipeWire's mapped buffer (or dropped on error); release the capture
    // slot immediately so Wayland capture can reuse it.
    {
        let shared = active.shared.borrow();
        let _ = shared.event_tx.send(PwStreamEvent::FrameConsumed {
            stream_id,
            pool_generation: frame.pool_generation,
            slot_index: frame.slot_index,
        });
    }

    // Drive the PipeWire graph whenever this output stream is the active driver node.
    if ffi::stream_is_driving(&active.stream) {
        ffi::stream_trigger_process(&active.stream);
    }
}

/// Strictly quarantined single-operation FFI helpers for PipeWire/libspa raw buffers and metadata.
///
/// Every `unsafe` block in this module is restricted to a single unsafe operation
/// (`multiple_unsafe_ops_per_block = "deny"`) with an explicit `// SAFETY:` proof, and all
/// raw-pointer helpers are marked `unsafe fn` with explicit `# Safety` contracts.
mod ffi;

#[cfg(test)]
mod tests;
