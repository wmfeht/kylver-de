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

        let valid_node_id = (raw_node_id != PW_ID_INVALID).then_some(raw_node_id);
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
            StreamState::Paused => {
                let effective_id = valid_node_id
                    .or(self.reported_node_id)
                    .unwrap_or(PW_ID_INVALID);
                if let Some(id) = valid_node_id
                    && self.reported_node_id.is_none()
                {
                    self.reported_node_id = Some(id);
                    assigned_node_id = Some(id);
                }
                self.state = StreamLifecycle::Paused {
                    node_id: effective_id,
                };
                CapturePacing::Paused
            }
            StreamState::Streaming => {
                let effective_id = valid_node_id
                    .or(self.reported_node_id)
                    .unwrap_or(PW_ID_INVALID);
                if let Some(id) = valid_node_id
                    && self.reported_node_id.is_none()
                {
                    self.reported_node_id = Some(id);
                    assigned_node_id = Some(id);
                }
                self.state = StreamLifecycle::Streaming {
                    node_id: effective_id,
                };
                CapturePacing::Active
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
    for rect in rects {
        if rect.width <= 0 || rect.height <= 0 {
            continue;
        }
        let x0 = i64::from(rect.x).clamp(0, max_x);
        let y0 = i64::from(rect.y).clamp(0, max_y);
        let x1 = i64::from(rect.x)
            .saturating_add(i64::from(rect.width))
            .clamp(0, max_x);
        let y1 = i64::from(rect.y)
            .saturating_add(i64::from(rect.height))
            .clamp(0, max_y);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let Ok(x) = i32::try_from(x0) else {
            continue;
        };
        let Ok(y) = i32::try_from(y0) else {
            continue;
        };
        let Ok(width) = i32::try_from(x1 - x0) else {
            continue;
        };
        let Ok(height) = i32::try_from(y1 - y0) else {
            continue;
        };
        clamped.push(DamageRect {
            x,
            y,
            width,
            height,
        });
    }

    if clamped.len() > MAX_DAMAGE_RECTS {
        let overflow = clamped.split_off(MAX_DAMAGE_RECTS - 1);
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
        if max_rx > min_x
            && max_ry > min_y
            && let (Ok(x), Ok(y), Ok(width), Ok(height)) = (
                i32::try_from(min_x),
                i32::try_from(min_y),
                i32::try_from(max_rx - min_x),
                i32::try_from(max_ry - min_y),
            )
        {
            clamped.push(DamageRect {
                x,
                y,
                width,
                height,
            });
        }
    }

    clamped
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
        if frame_width > 0
            && frame_height > 0
            && let (Ok(width), Ok(height)) =
                (i32::try_from(frame_width), i32::try_from(frame_height))
        {
            return vec![DamageRect {
                x: 0,
                y: 0,
                width,
                height,
            }];
        }
        return Vec::new();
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

fn build_dmabuf_format_pod(
    size: Rectangle,
    spa_fmt: VideoFormat,
    modifiers: &[u64],
    allow_dont_fixate: bool,
    fr_props: &[Property; 2],
) -> Result<Vec<u8>, PwError> {
    let mod_values: Vec<i64> = if modifiers.is_empty() {
        vec![DRM_FORMAT_MOD_INVALID as i64]
    } else {
        modifiers.iter().map(|&m| m as i64).collect()
    };

    let mut modifier_flags = PropertyFlags::MANDATORY;
    if allow_dont_fixate && mod_values.len() > 1 {
        modifier_flags |= PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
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
            Property::new(FormatProperties::VideoSize.as_raw(), Value::Rectangle(size)),
            fr_props[0].clone(),
            fr_props[1].clone(),
        ],
    };
    serialize_pod_object(&obj)
}

fn build_shm_format_pod(
    size: Rectangle,
    shm_formats_cfg: &[PixelFormat],
    fr_props: &[Property; 2],
) -> Result<Vec<u8>, PwError> {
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
            Property::new(FormatProperties::VideoSize.as_raw(), Value::Rectangle(size)),
            fr_props[0].clone(),
            fr_props[1].clone(),
        ],
    };
    serialize_pod_object(&shm_obj)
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
///    `BGRA`, and `RGBA` without `SPA_FORMAT_VIDEO_modifier`.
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
    let fr_props = framerate_properties(cfg.effective_max_refresh_hz());
    let mut pods = Vec::new();

    for offer in &cfg.dmabuf_formats {
        let Some(pixel_fmt) = PixelFormat::from_fourcc(offer.fourcc) else {
            continue;
        };
        let spa_fmt = pixel_fmt.to_spa_video_format();
        pods.push(build_dmabuf_format_pod(
            size,
            spa_fmt,
            &offer.modifiers,
            true,
            &fr_props,
        )?);
    }

    pods.push(build_shm_format_pod(size, &cfg.shm_formats, &fr_props)?);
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
        let fr_props = framerate_properties(cfg.effective_max_refresh_hz());
        let shm_pod = build_shm_format_pod(size, &cfg.shm_formats, &fr_props)?;
        return Ok(FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: None,
            format_pods: vec![shm_pod],
        });
    }

    let (is_dmabuf, allocation) = if allow_dmabuf {
        match parsed.modifier {
            Some(modifier) => (true, BufferAllocationKind::Dmabuf { modifier }),
            None => (false, BufferAllocationKind::MemFd),
        }
    } else {
        (false, BufferAllocationKind::MemFd)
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
    let fr_props = framerate_properties(cfg.effective_max_refresh_hz());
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
        pods.push(build_dmabuf_format_pod(
            size,
            negotiated.format.to_spa_video_format(),
            &[modifier],
            false,
            &fr_props,
        )?);
    }
    pods.push(build_shm_format_pod(size, &cfg.shm_formats, &fr_props)?);

    Ok((chosen_modifier, pods))
}

/// Parses a `SPA_TYPE_OBJECT_Format` pod (either a `ParamType::Format` from PipeWire
/// `param_changed` or a serialized `ParamType::EnumFormat` pod) into [`ParsedVideoFormat`].
pub fn parse_video_format_pod(pod: &Pod) -> Result<ParsedVideoFormat, PwError> {
    let mut info = VideoInfoRaw::new();
    let parsed_by_spa = info.parse(pod).is_ok();

    let (_, value) = PodDeserializer::deserialize_any_from(pod.as_bytes())
        .map_err(|err| PwError::PodParse(format!("{err:?}")))?;
    let Value::Object(obj) = value else {
        return Err(PwError::PodParse("expected SPA Object pod".to_owned()));
    };
    if obj.type_ != SpaTypes::ObjectParamFormat.as_raw() {
        return Err(PwError::PodParse(format!(
            "unexpected SPA object type {}, expected ObjectParamFormat",
            obj.type_
        )));
    }

    let mut media_type: Option<u32> = None;
    let mut media_subtype: Option<u32> = None;
    let mut format_raw: Option<u32> = if parsed_by_spa && info.format() != VideoFormat::Unknown {
        Some(info.format().as_raw())
    } else {
        None
    };
    let mut size: Option<Rectangle> =
        if parsed_by_spa && info.size().width > 0 && info.size().height > 0 {
            Some(info.size())
        } else {
            None
        };
    let mut framerate = if parsed_by_spa && info.framerate().denom > 0 {
        info.framerate()
    } else {
        Fraction { num: 0, denom: 1 }
    };
    let mut modifiers: Vec<u64> = Vec::new();
    let mut prop_dont_fixate = false;
    let dont_fixate_flag = PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);

    for prop in &obj.properties {
        let key = prop.key;
        if key == FormatProperties::MediaType.as_raw() {
            if let Value::Id(id) = prop.value {
                media_type = Some(id.0);
            }
        } else if key == FormatProperties::MediaSubtype.as_raw() {
            if let Value::Id(id) = prop.value {
                media_subtype = Some(id.0);
            }
        } else if key == FormatProperties::VideoFormat.as_raw() {
            if format_raw.is_none() {
                format_raw = extract_id_value(&prop.value);
            }
        } else if key == FormatProperties::VideoSize.as_raw() {
            if size.is_none() {
                size = extract_rectangle_value(&prop.value);
            }
        } else if key == FormatProperties::VideoFramerate.as_raw() {
            if let Some(fr) = extract_fraction_value(&prop.value) {
                framerate = fr;
            }
        } else if key == FormatProperties::VideoModifier.as_raw() {
            prop_dont_fixate = prop.flags.contains(dont_fixate_flag);
            modifiers = extract_long_values(&prop.value)
                .into_iter()
                .map(|v| v as u64)
                .collect();
        }
    }

    if media_type != Some(MediaType::Video.as_raw())
        || media_subtype != Some(MediaSubtype::Raw.as_raw())
    {
        return Err(PwError::PodParse(
            "format pod is not MediaType::Video / MediaSubtype::Raw".to_owned(),
        ));
    }

    let spa_fmt = format_raw
        .map(VideoFormat::from_raw)
        .ok_or_else(|| PwError::PodParse("missing SPA_FORMAT_VIDEO_format".to_owned()))?;
    let format = PixelFormat::from_spa_video_format(spa_fmt)
        .ok_or_else(|| PwError::PodParse(format!("unsupported SPA video format {spa_fmt:?}")))?;
    let rect = size.ok_or_else(|| PwError::PodParse("missing SPA_FORMAT_VIDEO_size".to_owned()))?;
    if rect.width == 0 || rect.height == 0 {
        return Err(PwError::PodParse(
            "SPA_FORMAT_VIDEO_size has zero width or height".to_owned(),
        ));
    }

    let raw_flags = info.as_raw().flags;
    if parsed_by_spa && (raw_flags & spa_sys::SPA_VIDEO_FLAG_MODIFIER) != 0 && modifiers.is_empty()
    {
        modifiers.push(info.modifier());
    }
    let modifier = modifiers.first().copied();
    let modifier_fixation_required =
        prop_dont_fixate || (raw_flags & spa_sys::SPA_VIDEO_FLAG_MODIFIER_FIXATION_REQUIRED) != 0;

    Ok(ParsedVideoFormat {
        format,
        width: rect.width,
        height: rect.height,
        framerate_num: framerate.num,
        framerate_denom: framerate.denom,
        modifier,
        modifiers,
        modifier_fixation_required,
    })
}

fn extract_id_value(value: &Value) -> Option<u32> {
    match value {
        Value::Id(id) => Some(id.0),
        Value::Choice(ChoiceValue::Id(Choice(_, choice_enum))) => match choice_enum {
            ChoiceEnum::None(id)
            | ChoiceEnum::Enum { default: id, .. }
            | ChoiceEnum::Flags { default: id, .. }
            | ChoiceEnum::Range { default: id, .. }
            | ChoiceEnum::Step { default: id, .. } => Some(id.0),
        },
        _ => None,
    }
}

fn extract_long_values(value: &Value) -> Vec<i64> {
    match value {
        Value::Long(v) => vec![*v],
        Value::Choice(ChoiceValue::Long(Choice(_, choice_enum))) => match choice_enum {
            ChoiceEnum::None(v)
            | ChoiceEnum::Range { default: v, .. }
            | ChoiceEnum::Step { default: v, .. } => vec![*v],
            ChoiceEnum::Enum {
                default,
                alternatives,
            } => {
                let mut out = Vec::with_capacity(alternatives.len().saturating_add(1));
                out.push(*default);
                for &alt in alternatives {
                    if !out.contains(&alt) {
                        out.push(alt);
                    }
                }
                out
            }
            ChoiceEnum::Flags { default, flags } => {
                let mut out = Vec::with_capacity(flags.len().saturating_add(1));
                out.push(*default);
                for &flag in flags {
                    if !out.contains(&flag) {
                        out.push(flag);
                    }
                }
                out
            }
        },
        _ => Vec::new(),
    }
}

fn extract_rectangle_value(value: &Value) -> Option<Rectangle> {
    match value {
        Value::Rectangle(r) => Some(*r),
        Value::Choice(ChoiceValue::Rectangle(Choice(_, choice_enum))) => match choice_enum {
            ChoiceEnum::None(r)
            | ChoiceEnum::Enum { default: r, .. }
            | ChoiceEnum::Flags { default: r, .. }
            | ChoiceEnum::Range { default: r, .. }
            | ChoiceEnum::Step { default: r, .. } => Some(*r),
        },
        _ => None,
    }
}

fn extract_fraction_value(value: &Value) -> Option<Fraction> {
    match value {
        Value::Fraction(f) => Some(*f),
        Value::Choice(ChoiceValue::Fraction(Choice(_, choice_enum))) => match choice_enum {
            ChoiceEnum::None(f)
            | ChoiceEnum::Enum { default: f, .. }
            | ChoiceEnum::Flags { default: f, .. }
            | ChoiceEnum::Range { default: f, .. }
            | ChoiceEnum::Step { default: f, .. } => Some(*f),
        },
        _ => None,
    }
}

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
    _listener: StreamListener<Rc<RefCell<SharedStreamState>>>,
    shared: Rc<RefCell<SharedStreamState>>,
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

    let shared = Rc::new(RefCell::new(SharedStreamState {
        stream_id,
        config,
        lifecycle: StreamStateMachine::new(),
        negotiated: None,
        seq: 0,
        event_tx: event_tx.clone(),
    }));

    let listener = match stream
        .add_local_listener_with_user_data(Rc::clone(&shared))
        .state_changed(|stream_ref, user_data, _old, new_state| {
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
        })
        .param_changed(|stream_ref, user_data, id, maybe_pod| {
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

            if parsed.modifier.is_some() && !stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
                warn!(
                    stream_id,
                    modifier = ?parsed.modifier,
                    "client negotiated modifier-bearing format on MAP_BUFFERS SHM stream; enforcing MemFd/MemPtr buffer params"
                );
            }

            let default_slots = i32::try_from(DEFAULT_POOL_SLOTS).unwrap_or(3);
            let action = match resolve_format_negotiation(
                &cfg_snapshot,
                &parsed,
                STREAM_CONNECT_FLAGS,
                default_slots,
            ) {
                Ok(action) => action,
                Err(err) => {
                    warn!(
                        stream_id,
                        error = %err,
                        "failed to resolve negotiated PipeWire format parameters"
                    );
                    return;
                }
            };

            match action {
                FormatNegotiationAction::UpdateEnumFormat {
                    chosen_modifier,
                    format_pods,
                } => {
                    let mut pod_refs: Vec<&Pod> = format_pods
                        .iter()
                        .filter_map(|bytes| Pod::from_bytes(bytes))
                        .collect();
                    if !pod_refs.is_empty()
                        && let Err(err) = stream_ref.update_params(&mut pod_refs)
                    {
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
                    let mut pod_refs: Vec<&Pod> = param_pods
                        .iter()
                        .filter_map(|bytes| Pod::from_bytes(bytes))
                        .collect();
                    if !pod_refs.is_empty()
                        && let Err(err) = stream_ref.update_params(&mut pod_refs)
                    {
                        warn!(stream_id, error = %err, "pw_stream_update_params failed");
                    }

                    let _ = event_tx.send(PwStreamEvent::FormatNegotiated {
                        stream_id,
                        format: parsed,
                        allocation,
                    });
                }
            }
        })
        .register()
    {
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
        pw_buf.write_metas(frame.pts_ns, seq, &damage, frame.cursor.as_ref());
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
mod ffi {
    use super::*;

    /// Lifetime-tied RAII wrapper around a dequeued PipeWire `pw_buffer`.
    ///
    /// Borrows `&'a Stream` exclusively for the duration between `pw_stream_dequeue_buffer`
    /// and `pw_stream_queue_buffer`, guaranteeing the buffer is returned to PipeWire on [`Self::queue`]
    /// or [`Drop`] without exposing raw pointers or unbounded lifetimes to callers.
    pub(super) struct DequeuedBuffer<'a> {
        stream: &'a Stream,
        raw: NonNull<pw_sys::pw_buffer>,
    }

    impl<'a> DequeuedBuffer<'a> {
        /// Dequeues the next available PipeWire buffer from `stream`.
        pub(super) fn dequeue(stream: &'a Stream) -> Option<Self> {
            #[expect(
                unsafe_code,
                reason = "pipewire 0.8 requires dequeue_raw_buffer to access spa_buffer metadata and mapped plane pointers"
            )]
            // SAFETY: `stream` is a live PipeWire stream accessed exclusively on the
            // `pw-screencast` main-loop thread; `dequeue_raw_buffer` returns either NULL or a
            // valid `pw_buffer` owned by `stream` until queued back.
            let raw = unsafe { stream.dequeue_raw_buffer() };
            NonNull::new(raw).map(|raw| Self { stream, raw })
        }

        /// Copies packed frame bytes into PipeWire's mapped primary plane (`spa_data[0].data`)
        /// without modifying `spa_data[0].fd` or `spa_data[0].type_`, and updates `spa_chunk`.
        pub(super) fn populate_primary_plane_from_bytes(
            &mut self,
            bytes: &[u8],
            stride: i32,
        ) -> bool {
            let Some(spa_buf) = self.spa_buffer() else {
                return false;
            };
            // SAFETY: `spa_buf` belongs exclusively to `self` while this buffer is dequeued.
            let Some(datas) = ({
                #[expect(
                    unsafe_code,
                    reason = "borrowing PipeWire spa_data slice scoped strictly to &mut self"
                )]
                // SAFETY: `spa_buf` is valid, aligned, and uniquely owned by `self` until `Drop`.
                unsafe {
                    spa_buffer_datas_mut(spa_buf)
                }
            }) else {
                return false;
            };
            let Some(plane) = datas.first_mut() else {
                return false;
            };
            if plane.data.is_null() {
                return false;
            }
            let maxsize = plane.maxsize as usize;
            if bytes.len() > maxsize {
                return false;
            }
            let Some(chunk) = ({
                #[expect(
                    unsafe_code,
                    reason = "borrowing PipeWire spa_chunk scoped strictly to &mut self"
                )]
                // SAFETY: `plane.chunk` is owned by `self`'s dequeued `pw_buffer` and checked for
                // non-null and alignment inside `spa_data_chunk_mut`.
                unsafe {
                    spa_data_chunk_mut(plane.chunk)
                }
            }) else {
                return false;
            };

            #[expect(
                unsafe_code,
                reason = "copying frame bytes into PipeWire-mapped spa_data.data buffer"
            )]
            // SAFETY: `plane.data` is non-null and PipeWire guarantees at least `maxsize >= bytes.len()`
            // writable bytes that do not overlap `bytes`.
            unsafe {
                copy_to_mem_ptr(plane.data, maxsize, bytes);
            }

            chunk.offset = 0;
            chunk.size = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            chunk.stride = stride;
            chunk.flags = 0;
            true
        }

        /// Marks the primary plane's `spa_chunk` as empty and corrupted (`SPA_CHUNK_FLAG_CORRUPTED`)
        /// when frame population fails so consumers discard the recycled buffer cleanly.
        pub(super) fn mark_primary_plane_corrupted(&mut self) {
            let Some(spa_buf) = self.spa_buffer() else {
                return;
            };
            let Some(datas) = ({
                #[expect(
                    unsafe_code,
                    reason = "borrowing PipeWire spa_data slice to flag corrupted chunk"
                )]
                // SAFETY: `spa_buf` is valid, aligned, and uniquely owned by `self` until `Drop`.
                unsafe {
                    spa_buffer_datas_mut(spa_buf)
                }
            }) else {
                return;
            };
            if let Some(plane) = datas.first_mut()
                && let Some(chunk) = ({
                    #[expect(
                        unsafe_code,
                        reason = "borrowing PipeWire spa_chunk to set SPA_CHUNK_FLAG_CORRUPTED"
                    )]
                    // SAFETY: `plane.chunk` is owned by `self`'s dequeued `pw_buffer`.
                    unsafe {
                        spa_data_chunk_mut(plane.chunk)
                    }
                })
            {
                chunk.offset = 0;
                chunk.size = 0;
                chunk.stride = 0;
                chunk.flags = spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32;
            }
        }

        /// Populates `SPA_META_Header`, `SPA_META_VideoDamage`, and `SPA_META_Cursor` entries on
        /// the dequeued buffer (explicitly invalidating stale `SPA_META_Cursor` metadata with
        /// `id = 0` when `cursor` is `None`).
        pub(super) fn write_metas(
            &mut self,
            pts_ns: i64,
            seq: u64,
            damage: &[DamageRect],
            cursor: Option<&CursorState>,
        ) {
            let Some(spa_buf) = self.spa_buffer() else {
                return;
            };
            let Some(metas) = ({
                #[expect(
                    unsafe_code,
                    reason = "borrowing PipeWire spa_meta descriptor slice scoped strictly to &mut self"
                )]
                // SAFETY: `spa_buf` is valid, aligned, and uniquely owned by `self` until `Drop`.
                unsafe {
                    spa_buffer_metas(spa_buf)
                }
            }) else {
                return;
            };

            for meta in metas {
                if meta.type_ == spa_sys::SPA_META_Header {
                    let header = spa_sys::spa_meta_header {
                        flags: 0,
                        offset: 0,
                        pts: pts_ns,
                        dts_offset: 0,
                        seq,
                    };
                    #[expect(
                        unsafe_code,
                        reason = "writing SPA_META_Header into PipeWire-owned metadata memory"
                    )]
                    // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued `spa_buffer`
                    // and `write_meta_header` verifies non-null, alignment, and size.
                    unsafe {
                        write_meta_header(meta.data, meta.size as usize, header);
                    }
                } else if meta.type_ == spa_sys::SPA_META_VideoDamage {
                    #[expect(
                        unsafe_code,
                        reason = "writing SPA_META_VideoDamage regions into PipeWire-owned metadata memory"
                    )]
                    // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued `spa_buffer`
                    // and `write_meta_damage_regions` verifies non-null, alignment, and capacity.
                    unsafe {
                        write_meta_damage_regions(meta.data, meta.size as usize, damage);
                    }
                } else if meta.type_ == spa_sys::SPA_META_Cursor {
                    if let Some(cursor_state) = cursor {
                        #[expect(
                            unsafe_code,
                            reason = "writing SPA_META_Cursor into PipeWire-owned metadata memory"
                        )]
                        // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued
                        // `spa_buffer` and `write_meta_cursor` validates alignment and bounds.
                        unsafe {
                            write_meta_cursor(meta.data, meta.size as usize, cursor_state);
                        }
                    } else {
                        #[expect(
                            unsafe_code,
                            reason = "invalidating stale SPA_META_Cursor entry on recycled buffer"
                        )]
                        // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued
                        // `spa_buffer` and `write_meta_cursor_invalid` checks alignment and size.
                        unsafe {
                            write_meta_cursor_invalid(meta.data, meta.size as usize);
                        }
                    }
                }
            }
        }

        /// Returns this buffer to its owning PipeWire stream.
        pub(super) fn queue(self) {
            drop(self);
        }

        fn spa_buffer(&self) -> Option<NonNull<spa_sys::spa_buffer>> {
            if !self.raw.as_ptr().is_aligned() {
                return None;
            }
            #[expect(
                unsafe_code,
                reason = "reading pw_buffer.buffer pointer from a live dequeued PipeWire buffer"
            )]
            // SAFETY: `self.raw` is a non-null, aligned `pw_buffer` uniquely owned by `self`
            // until `Drop` calls `queue_raw_buffer`.
            let spa_ptr = unsafe { self.raw.as_ref() }.buffer;
            NonNull::new(spa_ptr).filter(|ptr| ptr.as_ptr().is_aligned())
        }
    }

    impl Drop for DequeuedBuffer<'_> {
        fn drop(&mut self) {
            #[expect(
                unsafe_code,
                reason = "returning a dequeued pw_buffer to its owning PipeWire stream on queue/drop"
            )]
            // SAFETY: `self.raw` was obtained from `dequeue_raw_buffer` on `self.stream` on the
            // `pw-screencast` main-loop thread and is queued back exactly once here.
            unsafe {
                self.stream.queue_raw_buffer(self.raw.as_ptr());
            }
        }
    }

    /// Returns `true` when `stream` is currently driving the PipeWire graph (`PW_STREAM_FLAG_DRIVER`).
    pub(super) fn stream_is_driving(stream: &Stream) -> bool {
        #[expect(
            unsafe_code,
            reason = "pipewire 0.9 gates Stream::is_driving behind feature v0_3_34; calling pw_stream_is_driving directly"
        )]
        // SAFETY: `stream.as_raw_ptr()` is a live `pw_stream` accessed on the `pw-screencast`
        // main-loop thread.
        unsafe {
            pw_sys::pw_stream_is_driving(stream.as_raw_ptr())
        }
    }

    /// Triggers a PipeWire graph processing cycle on a driving output stream after queueing a frame.
    pub(super) fn stream_trigger_process(stream: &Stream) {
        #[expect(
            unsafe_code,
            reason = "pipewire 0.9 gates Stream::trigger_process behind feature v0_3_34; calling pw_stream_trigger_process directly"
        )]
        // SAFETY: `stream.as_raw_ptr()` is a live `pw_stream` accessed on the `pw-screencast`
        // main-loop thread.
        let res = unsafe { pw_sys::pw_stream_trigger_process(stream.as_raw_ptr()) };
        if res < 0 {
            debug!(
                errno = -res,
                "pw_stream_trigger_process returned negative status"
            );
        }
    }

    /// Borrows `spa_buffer.datas` as a mutable slice tied to the lifetime of the caller's borrow.
    ///
    /// # Safety
    /// `spa_buf` must point to a valid, aligned `spa_buffer` uniquely owned by the current thread
    /// for the entire duration of lifetime `'a`, and `datas` must point to `n_datas` valid
    /// contiguous `spa_data` entries.
    #[expect(
        unsafe_code,
        reason = "borrowing PipeWire-allocated spa_buffer.datas array behind raw pointer"
    )]
    unsafe fn spa_buffer_datas_mut<'a>(
        spa_buf: NonNull<spa_sys::spa_buffer>,
    ) -> Option<&'a mut [spa_sys::spa_data]> {
        // SAFETY: Caller guarantees `spa_buf` is valid, aligned, and exclusively owned for `'a`.
        let buf_ref = unsafe { spa_buf.as_ref() };
        let (datas_ptr, n_datas) = (buf_ref.datas, buf_ref.n_datas as usize);
        if datas_ptr.is_null() || n_datas == 0 || !datas_ptr.is_aligned() {
            return None;
        }
        // SAFETY: Caller guarantees `datas_ptr` points to `n_datas` contiguous, aligned, uniquely
        // owned `spa_data` entries valid for `'a`.
        let slice = unsafe { std::slice::from_raw_parts_mut(datas_ptr, n_datas) };
        Some(slice)
    }

    /// Borrows `spa_buffer.metas` as a shared slice tied to the lifetime of the caller's borrow.
    ///
    /// # Safety
    /// `spa_buf` must point to a valid, aligned `spa_buffer` owned by the current thread for `'a`,
    /// and `metas` must point to `n_metas` valid contiguous `spa_meta` entries.
    #[expect(
        unsafe_code,
        reason = "borrowing PipeWire-allocated spa_buffer.metas array behind raw pointer"
    )]
    unsafe fn spa_buffer_metas<'a>(
        spa_buf: NonNull<spa_sys::spa_buffer>,
    ) -> Option<&'a [spa_sys::spa_meta]> {
        // SAFETY: Caller guarantees `spa_buf` is valid and aligned for `'a`.
        let buf_ref = unsafe { spa_buf.as_ref() };
        let (metas_ptr, n_metas) = (buf_ref.metas, buf_ref.n_metas as usize);
        if metas_ptr.is_null() || n_metas == 0 || !metas_ptr.is_aligned() {
            return None;
        }
        // SAFETY: Caller guarantees `metas_ptr` points to `n_metas` contiguous, aligned `spa_meta`
        // descriptors valid for `'a`.
        let slice = unsafe { std::slice::from_raw_parts(metas_ptr, n_metas) };
        Some(slice)
    }

    /// Borrows a `spa_chunk` pointer mutably after verifying non-null and alignment.
    ///
    /// # Safety
    /// If non-null, `chunk_ptr` must point to a valid, uniquely owned `spa_chunk` for `'a`.
    #[expect(
        unsafe_code,
        reason = "obtaining mutable reference to PipeWire spa_chunk metadata"
    )]
    unsafe fn spa_data_chunk_mut<'a>(
        chunk_ptr: *mut spa_sys::spa_chunk,
    ) -> Option<&'a mut spa_sys::spa_chunk> {
        if chunk_ptr.is_null() || !chunk_ptr.is_aligned() {
            return None;
        }
        // SAFETY: `chunk_ptr` was checked non-null and aligned, and caller guarantees exclusive
        // ownership for `'a`.
        unsafe { chunk_ptr.as_mut() }
    }

    /// Copies `src` (clamped to `maxsize`) into a writable non-overlapping destination pointer.
    ///
    /// # Safety
    /// If `dst` is non-null and `src` is non-empty, `dst` must point to at least `maxsize`
    /// writable bytes that do not overlap `src`.
    #[expect(
        unsafe_code,
        reason = "copying frame pixels into a PipeWire-mapped buffer plane"
    )]
    unsafe fn copy_to_mem_ptr(dst: *mut c_void, maxsize: usize, src: &[u8]) {
        let len = src.len().min(maxsize);
        if dst.is_null() || len == 0 {
            return;
        }
        // SAFETY: Caller guarantees `dst` is valid for `maxsize >= len` writable bytes
        // non-overlapping with `src`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), len);
        }
    }

    /// Writes `header` into a PipeWire `SPA_META_Header` slot.
    ///
    /// # Safety
    /// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
    /// owned by the current thread for the duration of this call.
    #[expect(
        unsafe_code,
        reason = "writing SPA_META_Header struct into PipeWire-allocated metadata slot"
    )]
    pub(super) unsafe fn write_meta_header(
        meta_data: *mut c_void,
        meta_size: usize,
        header: spa_sys::spa_meta_header,
    ) -> bool {
        let dst = meta_data.cast::<spa_sys::spa_meta_header>();
        if dst.is_null() || meta_size < size_of::<spa_sys::spa_meta_header>() || !dst.is_aligned() {
            return false;
        }
        // SAFETY: `dst` is non-null, aligned for `spa_meta_header`, and caller guarantees at least
        // `meta_size >= size_of::<spa_meta_header>()` writable bytes.
        unsafe {
            ptr::write(dst, header);
        }
        true
    }

    /// Writes a single `spa_meta_region` at `base.add(index)`.
    ///
    /// # Safety
    /// `base` must be non-null, aligned for `spa_meta_region`, and valid for writes at offset
    /// `index`.
    #[expect(
        unsafe_code,
        reason = "writing SPA_META_VideoDamage entry into bounds-checked metadata array"
    )]
    unsafe fn write_single_region(
        base: *mut spa_sys::spa_meta_region,
        index: usize,
        region: spa_sys::spa_meta_region,
    ) {
        // SAFETY: Caller verified `index < capacity` within the allocated `spa_meta_region` array.
        let slot_ptr = unsafe { base.add(index) };

        // SAFETY: `slot_ptr` is in-bounds, non-null, and properly aligned for `spa_meta_region`.
        unsafe {
            ptr::write(slot_ptr, region);
        }
    }

    /// Writes up to [`MAX_DAMAGE_RECTS`] clamped damage regions (plus a terminating `0×0` sentinel
    /// when capacity permits) into a `SPA_META_VideoDamage` metadata slot.
    ///
    /// # Safety
    /// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
    /// owned by the current thread for the duration of this call.
    #[expect(
        unsafe_code,
        reason = "populating SPA_META_VideoDamage regions in PipeWire-allocated metadata slot"
    )]
    pub(super) unsafe fn write_meta_damage_regions(
        meta_data: *mut c_void,
        meta_size: usize,
        clamped_rects: &[DamageRect],
    ) -> usize {
        let entry_size = size_of::<spa_sys::spa_meta_region>();
        let base = meta_data.cast::<spa_sys::spa_meta_region>();
        if base.is_null() || entry_size == 0 || meta_size < entry_size || !base.is_aligned() {
            return 0;
        }
        let capacity = (meta_size / entry_size).min(MAX_DAMAGE_RECTS);
        let count = clamped_rects.len().min(capacity);

        for (idx, rect) in clamped_rects.iter().take(count).enumerate() {
            let region = spa_sys::spa_meta_region {
                region: spa_sys::spa_region {
                    position: spa_sys::spa_point {
                        x: rect.x,
                        y: rect.y,
                    },
                    size: spa_sys::spa_rectangle {
                        width: u32::try_from(rect.width).unwrap_or(0),
                        height: u32::try_from(rect.height).unwrap_or(0),
                    },
                },
            };
            // SAFETY: `idx < count <= capacity`, `base` is non-null/aligned, and `meta_size` covers
            // `capacity` entries.
            unsafe {
                write_single_region(base, idx, region);
            }
        }

        // Write an empty terminating sentinel region when slots remain, matching PipeWire's
        // `spa_meta_region_is_valid` convention.
        if count < capacity {
            let sentinel = spa_sys::spa_meta_region {
                region: spa_sys::spa_region {
                    position: spa_sys::spa_point { x: 0, y: 0 },
                    size: spa_sys::spa_rectangle {
                        width: 0,
                        height: 0,
                    },
                },
            };
            // SAFETY: `count < capacity`, `base` is non-null/aligned, and `meta_size` covers
            // `capacity` entries.
            unsafe {
                write_single_region(base, count, sentinel);
            }
        }

        count
    }

    /// Writes an invalid (`id = 0`) `SPA_META_Cursor` header to clear stale cursor metadata on a
    /// recycled PipeWire buffer when no cursor update is attached.
    ///
    /// # Safety
    /// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
    /// owned by the current thread for the duration of this call.
    #[expect(
        unsafe_code,
        reason = "writing id = 0 SPA_META_Cursor invalidation header"
    )]
    pub(super) unsafe fn write_meta_cursor_invalid(
        meta_data: *mut c_void,
        meta_size: usize,
    ) -> bool {
        let dst = meta_data.cast::<spa_sys::spa_meta_cursor>();
        if dst.is_null() || meta_size < size_of::<spa_sys::spa_meta_cursor>() || !dst.is_aligned() {
            return false;
        }
        let invalid = spa_sys::spa_meta_cursor {
            id: 0,
            flags: 0,
            position: spa_sys::spa_point { x: 0, y: 0 },
            hotspot: spa_sys::spa_point { x: 0, y: 0 },
            bitmap_offset: 0,
        };
        // SAFETY: `dst` is non-null, aligned for `spa_meta_cursor`, and `meta_size` fits it.
        unsafe {
            write_cursor_struct(dst, invalid);
        }
        true
    }

    /// Writes `SPA_META_Cursor` (position, hotspot, and optional embedded `spa_meta_bitmap` +
    /// sprite pixels) into a PipeWire metadata slot with strict checked geometry validation.
    ///
    /// # Safety
    /// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
    /// owned by the current thread for the duration of this call.
    #[expect(
        unsafe_code,
        reason = "writing SPA_META_Cursor header, embedded bitmap, and sprite pixels"
    )]
    pub(super) unsafe fn write_meta_cursor(
        meta_data: *mut c_void,
        meta_size: usize,
        cursor: &CursorState,
    ) -> bool {
        const {
            assert!(
                size_of::<spa_sys::spa_meta_cursor>()
                    .is_multiple_of(align_of::<spa_sys::spa_meta_bitmap>())
            );
            assert!(
                align_of::<spa_sys::spa_meta_cursor>() >= align_of::<spa_sys::spa_meta_bitmap>()
            );
        }

        let cursor_hdr_size = size_of::<spa_sys::spa_meta_cursor>();
        let bitmap_hdr_size = size_of::<spa_sys::spa_meta_bitmap>();
        let cursor_ptr = meta_data.cast::<spa_sys::spa_meta_cursor>();
        if cursor_ptr.is_null() || meta_size < cursor_hdr_size || !cursor_ptr.is_aligned() {
            return false;
        }

        let base_u8 = meta_data.cast::<u8>();
        let cursor_id = u32::try_from(cursor.generation.max(1)).unwrap_or(1);

        if !cursor.visible {
            let can_write_empty_bitmap = cursor_hdr_size
                .checked_add(bitmap_hdr_size)
                .is_some_and(|needed| needed <= meta_size);
            let meta_cursor = spa_sys::spa_meta_cursor {
                id: cursor_id,
                flags: 0,
                position: spa_sys::spa_point {
                    x: cursor.x,
                    y: cursor.y,
                },
                hotspot: spa_sys::spa_point {
                    x: cursor.hotspot_x,
                    y: cursor.hotspot_y,
                },
                bitmap_offset: if can_write_empty_bitmap {
                    u32::try_from(cursor_hdr_size).unwrap_or(0)
                } else {
                    0
                },
            };
            // SAFETY: `cursor_ptr` is non-null, aligned, and `meta_size >= cursor_hdr_size`.
            unsafe {
                write_cursor_struct(cursor_ptr, meta_cursor);
            }
            if can_write_empty_bitmap {
                // Non-zero valid SPA video format with 0x0 size signals an intentionally hidden
                // cursor while keeping `spa_meta_bitmap_is_valid` true for OBS/WebRTC consumers.
                let empty_bitmap = spa_sys::spa_meta_bitmap {
                    format: cursor.bitmap_format.to_spa_video_format().as_raw(),
                    size: spa_sys::spa_rectangle {
                        width: 0,
                        height: 0,
                    },
                    stride: 0,
                    offset: 0,
                };
                // SAFETY: `cursor_hdr_size + bitmap_hdr_size <= meta_size` was checked above and
                // alignment was proven by `const` assertion and verified at runtime.
                unsafe {
                    write_bitmap_struct_at(base_u8, cursor_hdr_size, empty_bitmap);
                }
            }
            return true;
        }

        let validated_bitmap: Option<&[u8]> = cursor.bitmap_bytes.as_deref().and_then(|bytes| {
            if cursor.bitmap_width == 0 || cursor.bitmap_height == 0 {
                return None;
            }
            let min_stride = cursor.bitmap_width.checked_mul(4)?;
            if cursor.bitmap_stride < min_stride || i32::try_from(cursor.bitmap_stride).is_err() {
                return None;
            }
            let stride_usize = usize::try_from(cursor.bitmap_stride).ok()?;
            let height_usize = usize::try_from(cursor.bitmap_height).ok()?;
            let required_bytes = stride_usize.checked_mul(height_usize)?;
            if required_bytes == 0 || required_bytes > bytes.len() {
                return None;
            }
            let total_needed = cursor_hdr_size
                .checked_add(bitmap_hdr_size)?
                .checked_add(required_bytes)?;
            if total_needed > meta_size {
                return None;
            }
            Some(&bytes[..required_bytes])
        });

        let bitmap_offset = if validated_bitmap.is_some() {
            u32::try_from(cursor_hdr_size).unwrap_or(0)
        } else {
            0
        };

        let meta_cursor = spa_sys::spa_meta_cursor {
            id: cursor_id,
            flags: 0,
            position: spa_sys::spa_point {
                x: cursor.x,
                y: cursor.y,
            },
            hotspot: spa_sys::spa_point {
                x: cursor.hotspot_x,
                y: cursor.hotspot_y,
            },
            bitmap_offset,
        };
        // SAFETY: `cursor_ptr` is non-null, aligned, and `meta_size >= cursor_hdr_size`.
        unsafe {
            write_cursor_struct(cursor_ptr, meta_cursor);
        }

        if let Some(pixels) = validated_bitmap {
            let meta_bitmap = spa_sys::spa_meta_bitmap {
                format: cursor.bitmap_format.to_spa_video_format().as_raw(),
                size: spa_sys::spa_rectangle {
                    width: cursor.bitmap_width,
                    height: cursor.bitmap_height,
                },
                stride: i32::try_from(cursor.bitmap_stride).unwrap_or(0),
                offset: u32::try_from(bitmap_hdr_size).unwrap_or(0),
            };
            // SAFETY: Checked arithmetic verified `cursor_hdr_size + bitmap_hdr_size <= meta_size`.
            unsafe {
                write_bitmap_struct_at(base_u8, cursor_hdr_size, meta_bitmap);
            }
            // SAFETY: Checked arithmetic verified `cursor_hdr_size + bitmap_hdr_size + pixels.len() <= meta_size`.
            unsafe {
                copy_bitmap_pixels_at(base_u8, cursor_hdr_size + bitmap_hdr_size, pixels);
            }
        }

        true
    }

    /// Writes `val` to `dst`.
    ///
    /// # Safety
    /// `dst` must be non-null, aligned for `spa_meta_cursor`, and valid for writes.
    #[expect(
        unsafe_code,
        reason = "writing SPA_META_Cursor header into validated metadata buffer"
    )]
    unsafe fn write_cursor_struct(
        dst: *mut spa_sys::spa_meta_cursor,
        val: spa_sys::spa_meta_cursor,
    ) {
        // SAFETY: Caller verified `dst` is non-null, aligned for `spa_meta_cursor`, and in-bounds.
        unsafe {
            ptr::write(dst, val);
        }
    }

    /// Writes `val` at `base.add(byte_offset)`.
    ///
    /// # Safety
    /// `base.add(byte_offset)` must be in-bounds of the caller's writable metadata allocation and
    /// aligned for `spa_meta_bitmap`.
    #[expect(
        unsafe_code,
        reason = "writing embedded spa_meta_bitmap into SPA_META_Cursor payload"
    )]
    unsafe fn write_bitmap_struct_at(
        base: *mut u8,
        byte_offset: usize,
        val: spa_sys::spa_meta_bitmap,
    ) {
        // SAFETY: Caller verified `byte_offset + size_of::<spa_meta_bitmap>() <= meta_size`.
        let bitmap_ptr = unsafe { base.add(byte_offset) }.cast::<spa_sys::spa_meta_bitmap>();
        if !bitmap_ptr.is_aligned() {
            return;
        }

        // SAFETY: `bitmap_ptr` is non-null, in-bounds, and verified aligned for `spa_meta_bitmap`.
        unsafe {
            ptr::write(bitmap_ptr, val);
        }
    }

    /// Copies `pixels` at `base.add(byte_offset)`.
    ///
    /// # Safety
    /// `base.add(byte_offset)` must point to at least `pixels.len()` writable bytes non-overlapping
    /// with `pixels`.
    #[expect(
        unsafe_code,
        reason = "copying cursor sprite pixels into SPA_META_Cursor payload"
    )]
    unsafe fn copy_bitmap_pixels_at(base: *mut u8, byte_offset: usize, pixels: &[u8]) {
        // SAFETY: Caller verified `byte_offset + pixels.len() <= meta_size`.
        let dst = unsafe { base.add(byte_offset) };

        // SAFETY: `dst` points to `pixels.len()` writable in-bounds bytes non-overlapping with `pixels`.
        unsafe {
            ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use pipewire::{
        spa::{
            param::{ParamType, format::FormatProperties, video::VideoFormat},
            pod::{Object, Pod, PropertyFlags, Value, deserialize::PodDeserializer},
            sys as spa_sys,
            utils::SpaTypes,
        },
        stream::StreamState,
    };

    use super::{
        BUFFER_ALIGN_BYTES, CapturePacing, MAX_DAMAGE_RECTS, PW_ID_INVALID, StreamConfig,
        StreamLifecycle, StreamStateMachine, build_fixated_format_pods, build_param_buffers_pod,
        build_param_meta_pods, build_stream_properties, build_video_format_pods,
        clamp_damage_rects, effective_damage_rects, ffi, parse_video_format_pod,
    };
    use crate::{
        dmabuf_pool::{
            DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
            DRM_FORMAT_XRGB8888, DmabufFormatOffer, PixelFormat,
        },
        wayland_capture::{CursorMode, CursorState, DamageRect},
    };

    fn sample_stream_config() -> StreamConfig {
        StreamConfig {
            stream_id: 7,
            session_label: "sess42".to_owned(),
            stream_index: 1,
            target_label: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            max_refresh_hz: 120,
            cursor_mode: CursorMode::Metadata,
            dmabuf_formats: vec![DmabufFormatOffer {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID],
            }],
            shm_formats: vec![
                PixelFormat::Xrgb8888,
                PixelFormat::Argb8888,
                PixelFormat::Abgr8888,
            ],
        }
    }

    #[test]
    fn stream_properties_follow_portal_naming_convention() {
        let cfg = sample_stream_config();
        let props = build_stream_properties(&cfg);
        assert_eq!(props.get("media.type"), Some("Video"));
        assert_eq!(props.get("media.category"), Some("Capture"));
        assert_eq!(props.get("media.role"), Some("Screen"));
        assert_eq!(props.get("node.name"), Some("kylver-screencast-sess42-1"));
        assert_eq!(
            props.get("node.description"),
            Some("Kylver ScreenCast (DP-1)")
        );
    }

    #[test]
    fn video_format_pods_serialize_round_trip_and_two_step_modifier_fixation() {
        let cfg = sample_stream_config();
        let pods = build_video_format_pods(&cfg).expect("build video format pods");
        assert_eq!(pods.len(), 2, "expected 1 DMA-BUF pod + 1 SHM fallback pod");

        // Pod 0: multi-modifier DMA-BUF pod sets DONT_FIXATE and exposes all modifiers.
        let dmabuf_pod = Pod::from_bytes(&pods[0]).expect("valid DMA-BUF pod bytes");
        let parsed_dmabuf = parse_video_format_pod(dmabuf_pod).expect("parse DMA-BUF format pod");
        assert_eq!(parsed_dmabuf.format, PixelFormat::Xrgb8888);
        assert_eq!((parsed_dmabuf.width, parsed_dmabuf.height), (1920, 1080));
        assert_eq!(parsed_dmabuf.modifier, Some(DRM_FORMAT_MOD_LINEAR));
        assert_eq!(
            parsed_dmabuf.modifiers,
            vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
        );
        assert!(parsed_dmabuf.modifier_fixation_required);

        // Verify SPA_POD_PROP_FLAG_DONT_FIXATE and MANDATORY are set on VideoModifier property.
        let (_, Value::Object(obj)) = PodDeserializer::deserialize_any_from(dmabuf_pod.as_bytes())
            .expect("deserialize DMA-BUF pod object")
        else {
            panic!("expected SPA Object");
        };
        let mod_prop = obj
            .properties
            .iter()
            .find(|p| p.key == FormatProperties::VideoModifier.as_raw())
            .expect("VideoModifier property");
        let dont_fixate_flag =
            PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
        assert!(
            mod_prop
                .flags
                .contains(PropertyFlags::MANDATORY | dont_fixate_flag)
        );

        // Step 2 fixation: build_fixated_format_pods selects a concrete modifier and omits
        // DONT_FIXATE so the next param_changed settles cleanly.
        let (chosen_mod, fixated_pods) =
            build_fixated_format_pods(&cfg, &parsed_dmabuf).expect("build fixated pods");
        assert_eq!(chosen_mod, Some(DRM_FORMAT_MOD_LINEAR));
        assert_eq!(fixated_pods.len(), 2);
        let fixated_pod = Pod::from_bytes(&fixated_pods[0]).expect("fixated pod bytes");
        let parsed_fixated = parse_video_format_pod(fixated_pod).expect("parse fixated pod");
        assert_eq!(parsed_fixated.modifier, Some(DRM_FORMAT_MOD_LINEAR));
        assert_eq!(parsed_fixated.modifiers, vec![DRM_FORMAT_MOD_LINEAR]);
        assert!(!parsed_fixated.modifier_fixation_required);

        // Single concrete modifier in initial config also omits DONT_FIXATE.
        let mut single_mod_cfg = sample_stream_config();
        single_mod_cfg.dmabuf_formats = vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }];
        let single_pods = build_video_format_pods(&single_mod_cfg).expect("single modifier pods");
        let parsed_single = parse_video_format_pod(Pod::from_bytes(&single_pods[0]).expect("pod"))
            .expect("parse single modifier pod");
        assert!(!parsed_single.modifier_fixation_required);

        // Incompatible modifier intersection during fixation falls back cleanly to SHM-only pod.
        let mut disjoint_negotiated = parsed_dmabuf.clone();
        disjoint_negotiated.modifiers = vec![0xdead_beef_u64];
        let (fallback_mod, fallback_pods) =
            build_fixated_format_pods(&single_mod_cfg, &disjoint_negotiated)
                .expect("build SHM fallback pods");
        assert_eq!(fallback_mod, None);
        assert_eq!(fallback_pods.len(), 1);
        let parsed_fb = parse_video_format_pod(Pod::from_bytes(&fallback_pods[0]).expect("pod"))
            .expect("parse fallback SHM pod");
        assert_eq!(parsed_fb.modifier, None);
        assert!(!parsed_fb.modifier_fixation_required);

        // Pod 1 of initial offer: SHM fallback without modifier.
        let shm_pod = Pod::from_bytes(&pods[1]).expect("valid SHM pod bytes");
        let parsed_shm = parse_video_format_pod(shm_pod).expect("parse SHM format pod");
        assert_eq!(parsed_shm.format, PixelFormat::Xrgb8888);
        assert_eq!((parsed_shm.width, parsed_shm.height), (1920, 1080));
        assert_eq!(parsed_shm.modifier, None);
        assert!(!parsed_shm.modifier_fixation_required);
    }

    #[test]
    fn param_buffers_and_param_meta_pods_encode_expected_properties() {
        let buf_bytes = build_param_buffers_pod(1280, 720, PixelFormat::Argb8888, false, 3)
            .expect("build ParamBuffers");
        let (_, Value::Object(buf_obj)) =
            PodDeserializer::deserialize_any_from(&buf_bytes).expect("parse ParamBuffers")
        else {
            panic!("expected SPA Object for ParamBuffers");
        };
        assert_eq!(buf_obj.type_, SpaTypes::ObjectParamBuffers.as_raw());
        assert_eq!(buf_obj.id, ParamType::Buffers.as_raw());
        assert!(buf_obj.properties.iter().any(|p| {
            p.key == spa_sys::SPA_PARAM_BUFFERS_align && p.value == Value::Int(BUFFER_ALIGN_BYTES)
        }));
        assert!(buf_obj.properties.iter().any(|p| {
            p.key == spa_sys::SPA_PARAM_BUFFERS_stride && p.value == Value::Int(1280 * 4)
        }));

        // Hidden cursor mode advertises Header + VideoDamage only.
        let hidden_metas = build_param_meta_pods(CursorMode::Hidden).expect("hidden metas");
        assert_eq!(hidden_metas.len(), 2);

        // Metadata cursor mode advertises Header + VideoDamage + Cursor.
        let cursor_metas = build_param_meta_pods(CursorMode::Metadata).expect("cursor metas");
        assert_eq!(cursor_metas.len(), 3);
        let (_, Value::Object(Object { properties, .. })) =
            PodDeserializer::deserialize_any_from(&cursor_metas[2]).expect("parse Cursor meta")
        else {
            panic!("expected SPA Object for ParamMeta");
        };
        assert!(properties.iter().any(|p| {
            p.key == spa_sys::SPA_PARAM_META_type
                && p.value == Value::Id(pipewire::spa::utils::Id(spa_sys::SPA_META_Cursor))
        }));
    }

    #[test]
    fn damage_rect_clamping_and_empty_full_frame_fallback() {
        // Empty damage list on a valid frame falls back to full-frame damage.
        assert_eq!(
            effective_damage_rects(&[], 1920, 1080),
            vec![DamageRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }]
        );

        // Negative, OOB, empty, and partially clipped rects.
        let raw = vec![
            DamageRect {
                x: -10,
                y: -20,
                width: 50,
                height: 60,
            }, // -> (0, 0, 40, 40)
            DamageRect {
                x: 1900,
                y: 1050,
                width: 100,
                height: 100,
            }, // -> (1900, 1050, 20, 30)
            DamageRect {
                x: 2000,
                y: 0,
                width: 50,
                height: 50,
            }, // completely OOB -> dropped
            DamageRect {
                x: 10,
                y: 10,
                width: 0,
                height: 10,
            }, // empty -> dropped
            DamageRect {
                x: 10,
                y: 10,
                width: -5,
                height: 10,
            }, // negative width -> dropped
        ];
        let clamped = clamp_damage_rects(&raw, 1920, 1080);
        assert_eq!(
            clamped,
            vec![
                DamageRect {
                    x: 0,
                    y: 0,
                    width: 40,
                    height: 40
                },
                DamageRect {
                    x: 1900,
                    y: 1050,
                    width: 20,
                    height: 30
                },
            ]
        );

        // >16 valid rects: first 15 preserved, remaining merged into 16th bounding box.
        let many: Vec<DamageRect> = (0..25)
            .map(|i| DamageRect {
                x: i * 10,
                y: i * 5,
                width: 8,
                height: 4,
            })
            .collect();
        let merged = clamp_damage_rects(&many, 1920, 1080);
        assert_eq!(merged.len(), MAX_DAMAGE_RECTS);
        // 16th rect must span from i=15 (x=150, y=75) to i=24 (x=240+8=248, y=120+4=124).
        assert_eq!(
            merged[15],
            DamageRect {
                x: 150,
                y: 75,
                width: 98,
                height: 49,
            }
        );
    }

    #[test]
    fn stream_lifecycle_state_machine_emits_node_id_once_and_gates_pacing() {
        let mut sm = StreamStateMachine::new();
        assert_eq!(*sm.state(), StreamLifecycle::Created);
        assert_eq!(sm.pacing(), CapturePacing::Paused);
        assert_eq!(sm.node_id(), None);

        // Connecting keeps pacing paused.
        let t1 = sm.on_pw_state_changed(&StreamState::Connecting, PW_ID_INVALID);
        assert_eq!(t1.state, StreamLifecycle::Connecting);
        assert_eq!(t1.assigned_node_id, None);
        assert_eq!(t1.pacing_change, None);

        // Paused with valid node_id emits assigned_node_id once (unblocking ScreenCast.Start).
        let t2 = sm.on_pw_state_changed(&StreamState::Paused, 77);
        assert_eq!(t2.state, StreamLifecycle::Paused { node_id: 77 });
        assert_eq!(t2.assigned_node_id, Some(77));
        assert_eq!(t2.pacing_change, None);

        // Streaming toggles pacing to Active without re-emitting assigned_node_id.
        let t3 = sm.on_pw_state_changed(&StreamState::Streaming, 77);
        assert_eq!(t3.state, StreamLifecycle::Streaming { node_id: 77 });
        assert_eq!(t3.assigned_node_id, None);
        assert_eq!(t3.pacing_change, Some(CapturePacing::Active));

        // Returning to Paused immediately toggles pacing back to Paused (0% idle GPU).
        let t4 = sm.on_pw_state_changed(&StreamState::Paused, 77);
        assert_eq!(t4.state, StreamLifecycle::Paused { node_id: 77 });
        assert_eq!(t4.assigned_node_id, None);
        assert_eq!(t4.pacing_change, Some(CapturePacing::Paused));

        // Streaming again -> Destroyed forces pacing to Paused and ignores subsequent events.
        let _ = sm.on_pw_state_changed(&StreamState::Streaming, 77);
        let t5 = sm.mark_destroyed();
        assert_eq!(t5.state, StreamLifecycle::Destroyed);
        assert_eq!(t5.pacing_change, Some(CapturePacing::Paused));

        let t6 = sm.on_pw_state_changed(&StreamState::Streaming, 77);
        assert_eq!(t6.state, StreamLifecycle::Destroyed);
        assert_eq!(t6.pacing_change, None);
    }

    #[test]
    fn spa_metadata_writers_populate_header_damage_and_cursor_safely() {
        // Header write test
        let mut header = spa_sys::spa_meta_header {
            flags: 0,
            offset: 0,
            pts: 0,
            dts_offset: 0,
            seq: 0,
        };
        #[expect(
            unsafe_code,
            reason = "testing unsafe write_meta_header on stack-owned spa_meta_header"
        )]
        // SAFETY: `&mut header` is valid, aligned, and uniquely owned for `size_of::<spa_meta_header>()`.
        let wrote_hdr = unsafe {
            ffi::write_meta_header(
                (&mut header as *mut spa_sys::spa_meta_header).cast(),
                size_of::<spa_sys::spa_meta_header>(),
                spa_sys::spa_meta_header {
                    flags: 0,
                    offset: 0,
                    pts: 987_654_321,
                    dts_offset: 0,
                    seq: 12,
                },
            )
        };
        assert!(wrote_hdr);
        assert_eq!(header.pts, 987_654_321);
        assert_eq!(header.seq, 12);

        // Damage regions write + sentinel termination test
        let mut regions = [spa_sys::spa_meta_region {
            region: spa_sys::spa_region {
                position: spa_sys::spa_point { x: 99, y: 99 },
                size: spa_sys::spa_rectangle {
                    width: 99,
                    height: 99,
                },
            },
        }; 4];
        #[expect(
            unsafe_code,
            reason = "testing unsafe write_meta_damage_regions on stack-owned region array"
        )]
        // SAFETY: `regions` is aligned and uniquely owned for `4 * size_of::<spa_meta_region>()`.
        let written = unsafe {
            ffi::write_meta_damage_regions(
                regions.as_mut_ptr().cast(),
                size_of::<spa_sys::spa_meta_region>() * 4,
                &[DamageRect {
                    x: 5,
                    y: 10,
                    width: 100,
                    height: 50,
                }],
            )
        };
        assert_eq!(written, 1);
        assert_eq!(regions[0].region.position.x, 5);
        assert_eq!(regions[0].region.size.width, 100);
        // Sentinel entry zeroed out
        assert_eq!(regions[1].region.size.width, 0);
        assert_eq!(regions[1].region.size.height, 0);

        // Visible cursor metadata write test (aligned backing storage)
        let mut cursor_buf = [0_u64; 32];
        let cursor_state = CursorState {
            visible: true,
            x: 320,
            y: 240,
            hotspot_x: 4,
            hotspot_y: 6,
            bitmap_width: 2,
            bitmap_height: 2,
            bitmap_stride: 8,
            bitmap_format: PixelFormat::from_fourcc(DRM_FORMAT_ARGB8888).expect("ARGB8888"),
            bitmap_bytes: Some(vec![0xaa; 16]),
            generation: 3,
        };
        #[expect(
            unsafe_code,
            reason = "testing unsafe write_meta_cursor on stack-owned aligned buffer"
        )]
        // SAFETY: `cursor_buf` is 8-byte aligned and uniquely owned for `size_of::<[u64; 32]>()`.
        let wrote_visible = unsafe {
            ffi::write_meta_cursor(
                cursor_buf.as_mut_ptr().cast(),
                size_of::<[u64; 32]>(),
                &cursor_state,
            )
        };
        assert!(wrote_visible);

        // Hidden cursor writes non-zero SPA format with 0x0 dimensions so consumers hide it.
        let hidden_cursor = CursorState {
            visible: false,
            bitmap_format: PixelFormat::Argb8888,
            ..CursorState::default()
        };
        #[expect(
            unsafe_code,
            reason = "testing unsafe write_meta_cursor for hidden cursor on stack-owned buffer"
        )]
        // SAFETY: `cursor_buf` is 8-byte aligned and uniquely owned for `size_of::<[u64; 32]>()`.
        let wrote_hidden = unsafe {
            ffi::write_meta_cursor(
                cursor_buf.as_mut_ptr().cast(),
                size_of::<[u64; 32]>(),
                &hidden_cursor,
            )
        };
        assert!(wrote_hidden);

        #[expect(
            unsafe_code,
            reason = "reading written spa_meta_bitmap back from stack-owned test buffer"
        )]
        // SAFETY: `cursor_buf` was just populated by `write_meta_cursor` with `spa_meta_cursor`
        // followed immediately by `spa_meta_bitmap` at `size_of::<spa_meta_cursor>()`.
        let hidden_bitmap = unsafe {
            std::ptr::read(
                cursor_buf
                    .as_ptr()
                    .cast::<u8>()
                    .wrapping_add(size_of::<spa_sys::spa_meta_cursor>())
                    .cast::<spa_sys::spa_meta_bitmap>(),
            )
        };
        assert_eq!(hidden_bitmap.format, VideoFormat::BGRA.as_raw());
        assert_eq!(hidden_bitmap.size.width, 0);
        assert_eq!(hidden_bitmap.size.height, 0);

        // Invalid cursor (frame.cursor == None) writes id = 0 to clear stale cursor state.
        #[expect(
            unsafe_code,
            reason = "testing unsafe write_meta_cursor_invalid on stack-owned buffer"
        )]
        // SAFETY: `cursor_buf` is 8-byte aligned and uniquely owned for `size_of::<[u64; 32]>()`.
        let wrote_invalid = unsafe {
            ffi::write_meta_cursor_invalid(cursor_buf.as_mut_ptr().cast(), size_of::<[u64; 32]>())
        };
        assert!(wrote_invalid);
        #[expect(
            unsafe_code,
            reason = "reading written spa_meta_cursor id back from stack-owned test buffer"
        )]
        // SAFETY: `cursor_buf` was just written by `write_meta_cursor_invalid`.
        let invalid_cursor =
            unsafe { std::ptr::read(cursor_buf.as_ptr().cast::<spa_sys::spa_meta_cursor>()) };
        assert_eq!(invalid_cursor.id, 0);
    }

    #[test]
    fn shm_only_and_invalid_modifier_format_pods_and_error_pacing() {
        // SHM-only config produces exactly 1 pod without modifier.
        let mut shm_only = sample_stream_config();
        shm_only.dmabuf_formats.clear();
        shm_only.shm_formats.clear();
        let pods = build_video_format_pods(&shm_only).expect("SHM-only pods");
        assert_eq!(pods.len(), 1);
        let parsed = parse_video_format_pod(Pod::from_bytes(&pods[0]).expect("pod bytes"))
            .expect("parse SHM-only pod");
        assert_eq!(parsed.format, PixelFormat::Xrgb8888);
        assert_eq!(parsed.modifier, None);
        assert!(!parsed.modifier_fixation_required);

        // Empty modifier list in DMA-BUF offer falls back to single DRM_FORMAT_MOD_INVALID (no DONT_FIXATE).
        let mut implicit_mod = sample_stream_config();
        implicit_mod.dmabuf_formats = vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: Vec::new(),
        }];
        let pods = build_video_format_pods(&implicit_mod).expect("implicit modifier pods");
        let parsed = parse_video_format_pod(Pod::from_bytes(&pods[0]).expect("pod bytes"))
            .expect("parse implicit modifier pod");
        assert_eq!(parsed.format, PixelFormat::Argb8888);
        assert_eq!(parsed.modifier, Some(DRM_FORMAT_MOD_INVALID));
        assert!(!parsed.modifier_fixation_required);

        // Error and Unconnected transitions force CapturePacing::Paused.
        let mut sm = StreamStateMachine::new();
        let t_stream = sm.on_pw_state_changed(&StreamState::Streaming, 99);
        assert_eq!(t_stream.assigned_node_id, Some(99));
        assert_eq!(t_stream.pacing_change, Some(CapturePacing::Active));

        let t_err = sm.on_pw_state_changed(&StreamState::Error("link lost".to_owned()), 99);
        assert_eq!(
            t_err.state,
            StreamLifecycle::Error {
                message: "link lost".to_owned()
            }
        );
        assert_eq!(t_err.pacing_change, Some(CapturePacing::Paused));

        let _ = sm.on_pw_state_changed(&StreamState::Streaming, 99);
        let t_unconn = sm.on_pw_state_changed(&StreamState::Unconnected, PW_ID_INVALID);
        assert_eq!(t_unconn.state, StreamLifecycle::Created);
        assert_eq!(t_unconn.pacing_change, Some(CapturePacing::Paused));
    }

    #[test]
    fn stream_format_and_buffer_negotiation_match_map_buffers_shm_capabilities() {
        use pipewire::{spa::buffer::DataType, stream::StreamFlags};

        use super::{
            FormatNegotiationAction, ParsedVideoFormat, STREAM_CONNECT_FLAGS,
            build_stream_format_pods, resolve_format_negotiation, stream_flags_support_dmabuf,
        };
        use crate::dmabuf_pool::BufferAllocationKind;

        assert_eq!(
            STREAM_CONNECT_FLAGS,
            StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS
        );
        assert!(!stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS));
        assert!(stream_flags_support_dmabuf(
            StreamFlags::DRIVER | StreamFlags::ALLOC_BUFFERS
        ));
        assert!(!stream_flags_support_dmabuf(
            StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS | StreamFlags::ALLOC_BUFFERS
        ));

        // Even if a caller populates dmabuf_formats, active MAP_BUFFERS streams advertise only
        // SHM EnumFormat pods with no SPA_FORMAT_VIDEO_modifier property.
        let cfg = sample_stream_config();
        assert!(!cfg.dmabuf_formats.is_empty());
        let stream_pods = build_stream_format_pods(&cfg).expect("build stream format pods");
        assert_eq!(
            stream_pods.len(),
            1,
            "MAP_BUFFERS stream must advertise only SHM EnumFormat pod"
        );

        let pod = Pod::from_bytes(&stream_pods[0]).expect("valid SHM stream pod");
        let parsed = parse_video_format_pod(pod).expect("parse SHM stream pod");
        assert_eq!(parsed.format, PixelFormat::Xrgb8888);
        assert_eq!(parsed.modifier, None);
        assert!(parsed.modifiers.is_empty());
        assert!(!parsed.modifier_fixation_required);

        let (_, Value::Object(obj)) =
            PodDeserializer::deserialize_any_from(pod.as_bytes()).expect("deserialize pod object")
        else {
            panic!("expected SPA Object");
        };
        assert!(
            !obj.properties
                .iter()
                .any(|p| p.key == FormatProperties::VideoModifier.as_raw()),
            "SHM stream EnumFormat must not carry SPA_FORMAT_VIDEO_modifier"
        );

        let expected_shm_mask: i32 =
            (1_i32 << DataType::MemFd.as_raw()) | (1_i32 << DataType::MemPtr.as_raw());
        let dmabuf_bit: i32 = 1_i32 << DataType::DmaBuf.as_raw();

        // 1. Standard SHM negotiation announces MemFd|MemPtr ParamBuffers and never DmaBuf.
        let action = resolve_format_negotiation(&cfg, &parsed, STREAM_CONNECT_FLAGS, 3)
            .expect("resolve SHM negotiation");
        let FormatNegotiationAction::AnnounceBuffers {
            allocation,
            param_pods,
        } = action
        else {
            panic!("expected AnnounceBuffers for SHM format");
        };
        assert_eq!(allocation, BufferAllocationKind::MemFd);
        let (_, Value::Object(buf_obj)) = PodDeserializer::deserialize_any_from(&param_pods[0])
            .expect("deserialize ParamBuffers")
        else {
            panic!("expected SPA Object for ParamBuffers");
        };
        let data_type = buf_obj
            .properties
            .iter()
            .find_map(|p| (p.key == spa_sys::SPA_PARAM_BUFFERS_dataType).then_some(&p.value))
            .expect("SPA_PARAM_BUFFERS_dataType property");
        assert_eq!(*data_type, Value::Int(expected_shm_mask));
        if let Value::Int(mask) = *data_type {
            assert_eq!(mask & dmabuf_bit, 0);
        }

        // 2. Defensive guard: if a consumer sends an unfixated modifier-bearing format under
        // MAP_BUFFERS, fall back to SHM-only EnumFormat instead of fixating a DMA-BUF modifier.
        let unfixated_dmabuf = ParsedVideoFormat {
            format: PixelFormat::Xrgb8888,
            width: 1920,
            height: 1080,
            framerate_num: 0,
            framerate_denom: 1,
            modifier: Some(DRM_FORMAT_MOD_LINEAR),
            modifiers: vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID],
            modifier_fixation_required: true,
        };
        let fallback_action =
            resolve_format_negotiation(&cfg, &unfixated_dmabuf, STREAM_CONNECT_FLAGS, 3)
                .expect("resolve unfixated fallback");
        let FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier,
            format_pods,
        } = fallback_action
        else {
            panic!("expected UpdateEnumFormat SHM fallback");
        };
        assert_eq!(chosen_modifier, None);
        assert_eq!(format_pods.len(), 1);
        let parsed_fb =
            parse_video_format_pod(Pod::from_bytes(&format_pods[0]).expect("fallback pod"))
                .expect("parse fallback pod");
        assert_eq!(parsed_fb.modifier, None);
        assert!(!parsed_fb.modifier_fixation_required);

        // 3. Defensive guard: even if a fixated modifier-bearing format arrives under MAP_BUFFERS,
        // never request SPA_DATA_DmaBuf in SPA_PARAM_Buffers.
        let fixated_dmabuf = ParsedVideoFormat {
            modifier_fixation_required: false,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            ..unfixated_dmabuf
        };
        let clamped_action =
            resolve_format_negotiation(&cfg, &fixated_dmabuf, STREAM_CONNECT_FLAGS, 3)
                .expect("resolve defensive MAP_BUFFERS format");
        let FormatNegotiationAction::AnnounceBuffers {
            allocation: clamped_alloc,
            param_pods: clamped_pods,
        } = clamped_action
        else {
            panic!("expected AnnounceBuffers for fixated format");
        };
        assert_eq!(clamped_alloc, BufferAllocationKind::MemFd);
        let (_, Value::Object(clamped_buf)) =
            PodDeserializer::deserialize_any_from(&clamped_pods[0])
                .expect("deserialize defensive ParamBuffers")
        else {
            panic!("expected SPA Object for ParamBuffers");
        };
        assert!(clamped_buf.properties.iter().any(|p| {
            p.key == spa_sys::SPA_PARAM_BUFFERS_dataType && p.value == Value::Int(expected_shm_mask)
        }));

        // 4. Contrast: when explicit ALLOC_BUFFERS (without MAP_BUFFERS) is used, DMA-BUF is
        // allowed and encodes 1 << SPA_DATA_DmaBuf.
        let alloc_action = resolve_format_negotiation(
            &cfg,
            &fixated_dmabuf,
            StreamFlags::DRIVER | StreamFlags::ALLOC_BUFFERS,
            3,
        )
        .expect("resolve ALLOC_BUFFERS DMA-BUF format");
        let FormatNegotiationAction::AnnounceBuffers {
            allocation: dmabuf_alloc,
            param_pods: dmabuf_pods,
        } = alloc_action
        else {
            panic!("expected AnnounceBuffers for ALLOC_BUFFERS");
        };
        assert_eq!(
            dmabuf_alloc,
            BufferAllocationKind::Dmabuf {
                modifier: DRM_FORMAT_MOD_LINEAR
            }
        );
        let (_, Value::Object(dmabuf_buf)) = PodDeserializer::deserialize_any_from(&dmabuf_pods[0])
            .expect("deserialize DMA-BUF ParamBuffers")
        else {
            panic!("expected SPA Object for ParamBuffers");
        };
        assert!(dmabuf_buf.properties.iter().any(|p| {
            p.key == spa_sys::SPA_PARAM_BUFFERS_dataType && p.value == Value::Int(dmabuf_bit)
        }));
    }
}
