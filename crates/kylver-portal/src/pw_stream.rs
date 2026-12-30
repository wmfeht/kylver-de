// SPDX-License-Identifier: MIT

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
    time::Duration,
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
        BufferAllocationKind, DEFAULT_POOL_SLOTS, DRM_FORMAT_MOD_INVALID, DmabufAllocatorBackend,
        DmabufFormatOffer, FrameGeometry, GbmAllocator, PixelFormat, PoolError,
        compute_frame_geometry, intersect_modifiers,
    },
    wayland_capture::{CursorMode, CursorState, DamageRect},
};

pub use ffi::{parse_pipewire_version, pipewire_library_version, pipewire_supports_sync_timeline};
pub use slots::{MAX_OUTSTANDING_LEASES, PwBufferExport};

pub const MAX_DAMAGE_RECTS: usize = 16;

pub const BUFFER_ALIGN_BYTES: i32 = 16;

pub const CURSOR_MAX_WIDTH: u32 = 128;

pub const CURSOR_MAX_HEIGHT: u32 = 128;

pub const PW_ID_INVALID: u32 = u32::MAX;

pub const STREAM_CONNECT_FLAGS: StreamFlags =
    StreamFlags::from_bits_truncate(StreamFlags::DRIVER.bits() | StreamFlags::ALLOC_BUFFERS.bits());

#[must_use]
pub const fn stream_flags_support_dmabuf(flags: StreamFlags) -> bool {
    flags.contains(StreamFlags::ALLOC_BUFFERS) && !flags.contains(StreamFlags::MAP_BUFFERS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePacing {
    Active,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamLifecycle {
    Created,
    Connecting,
    Paused { node_id: u32 },
    Streaming { node_id: u32 },
    Error { message: String },
    Destroyed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleTransition {
    pub state: StreamLifecycle,
    pub assigned_node_id: Option<u32>,
    pub pacing_change: Option<CapturePacing>,
}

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
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: StreamLifecycle::Created,
            reported_node_id: None,
            pacing: CapturePacing::Paused,
        }
    }

    #[must_use]
    pub const fn state(&self) -> &StreamLifecycle {
        &self.state
    }

    #[must_use]
    pub const fn node_id(&self) -> Option<u32> {
        self.reported_node_id
    }

    #[must_use]
    pub const fn pacing(&self) -> CapturePacing {
        self.pacing
    }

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    pub stream_id: u64,
    pub session_label: String,
    pub stream_index: usize,
    pub target_label: String,
    pub width: u32,
    pub height: u32,
    pub max_refresh_hz: u32,
    pub cursor_mode: CursorMode,
    pub dmabuf_device: Option<u64>,
    pub dmabuf_formats: Vec<DmabufFormatOffer>,
    pub shm_formats: Vec<PixelFormat>,
}

impl StreamConfig {
    #[must_use]
    pub fn node_name(&self) -> String {
        format!(
            "kylver-screencast-{}-{}",
            self.session_label, self.stream_index
        )
    }

    #[must_use]
    pub fn node_description(&self) -> String {
        format!("Kylver ScreenCast ({})", self.target_label)
    }

    #[must_use]
    pub const fn effective_max_refresh_hz(&self) -> u32 {
        if self.max_refresh_hz == 0 {
            60
        } else {
            self.max_refresh_hz
        }
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVideoFormat {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub framerate_num: u32,
    pub framerate_denom: u32,
    pub max_framerate_num: u32,
    pub max_framerate_denom: u32,
    pub modifier: Option<u64>,
    pub modifiers: Vec<u64>,
    pub modifier_fixation_required: bool,
}

impl ParsedVideoFormat {
    #[must_use]
    pub fn min_frame_interval(&self, fallback_max_hz: u32) -> Option<Duration> {
        let (num, denom) = if self.framerate_num > 0 && self.framerate_denom > 0 {
            (self.framerate_num, self.framerate_denom)
        } else if self.max_framerate_num > 0 && self.max_framerate_denom > 0 {
            (self.max_framerate_num, self.max_framerate_denom)
        } else if fallback_max_hz > 0 {
            (fallback_max_hz, 1)
        } else {
            return None;
        };
        let nanos = (1_000_000_000_u128 * u128::from(denom)) / u128::from(num);
        let clamped = u64::try_from(nanos).unwrap_or(u64::MAX);
        (clamped > 0).then(|| Duration::from_nanos(clamped))
    }
}

#[derive(Debug, Error)]
pub enum PwError {
    #[error("failed to serialize SPA pod: {0}")]
    PodSerialize(String),
    #[error("failed to parse SPA format pod: {0}")]
    PodParse(String),
    #[error("buffer geometry error: {0}")]
    Pool(#[from] PoolError),
    #[error("PipeWire engine initialization failed: {0}")]
    EngineInit(String),
    #[error("pw-screencast worker thread is not running")]
    EngineStopped,
}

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

fn colorimetry_properties(pixel_fmt: PixelFormat) -> [Property; 3] {
    let (range, transfer, primaries) = match pixel_fmt {
        PixelFormat::P010 => (
            spa_sys::SPA_VIDEO_COLOR_RANGE_16_235,
            ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
            ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
        ),
        PixelFormat::Nv12 => (
            spa_sys::SPA_VIDEO_COLOR_RANGE_16_235,
            spa_sys::SPA_VIDEO_TRANSFER_BT709,
            spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
        ),
        PixelFormat::Xbgr2101010 | PixelFormat::Abgr2101010 => (
            spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
            ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
            ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
        ),
        PixelFormat::Xrgb8888
        | PixelFormat::Argb8888
        | PixelFormat::Xbgr8888
        | PixelFormat::Abgr8888 => (
            spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
            spa_sys::SPA_VIDEO_TRANSFER_SRGB,
            spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
        ),
    };
    [
        Property::new(
            FormatProperties::VideoColorRange.as_raw(),
            Value::Id(Id(range)),
        ),
        Property::new(
            FormatProperties::VideoTransferFunction.as_raw(),
            Value::Id(Id(transfer)),
        ),
        Property::new(
            FormatProperties::VideoColorPrimaries.as_raw(),
            Value::Id(Id(primaries)),
        ),
    ]
}

impl VideoOffer {
    fn dmabuf(
        &self,
        pixel_fmt: PixelFormat,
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

        let colorimetry = colorimetry_properties(pixel_fmt);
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
                    Value::Id(Id(pixel_fmt.to_spa_video_format().as_raw())),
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
                colorimetry[0].clone(),
                colorimetry[1].clone(),
                colorimetry[2].clone(),
                self.fr_props[0].clone(),
                self.fr_props[1].clone(),
            ],
        };
        serialize_pod_object(&obj)
    }

    fn shm(&self, shm_formats_cfg: &[PixelFormat]) -> Result<Vec<u8>, PwError> {
        let mut unique = Vec::new();
        for &fmt in shm_formats_cfg {
            if !fmt.is_packed_rgb8() {
                continue;
            }
            let spa_fmt = fmt.to_spa_video_format();
            if !unique.contains(&spa_fmt) {
                unique.push(spa_fmt);
            }
        }
        let shm_formats = if unique.is_empty() {
            vec![VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBA]
        } else {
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

        let colorimetry = colorimetry_properties(PixelFormat::Xrgb8888);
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
                colorimetry[0].clone(),
                colorimetry[1].clone(),
                colorimetry[2].clone(),
                self.fr_props[0].clone(),
                self.fr_props[1].clone(),
            ],
        };
        serialize_pod_object(&shm_obj)
    }
}

fn ordered_dmabuf_offers(
    offers: &[DmabufFormatOffer],
    width: u32,
    height: u32,
) -> Vec<(PixelFormat, &[u64])> {
    let mut ordered = Vec::new();
    let mut seen = Vec::new();
    if PixelFormat::Nv12.supports_dimensions(width, height)
        && let Some(offer) = offers
            .iter()
            .find(|o| PixelFormat::from_fourcc(o.fourcc) == Some(PixelFormat::Nv12))
    {
        seen.push(PixelFormat::Nv12);
        ordered.push((PixelFormat::Nv12, offer.modifiers.as_slice()));
    }
    for offer in offers {
        let Some(fmt) = PixelFormat::from_fourcc(offer.fourcc) else {
            continue;
        };
        if !fmt.is_hdr() && fmt.supports_dimensions(width, height) && !seen.contains(&fmt) {
            seen.push(fmt);
            ordered.push((fmt, offer.modifiers.as_slice()));
        }
    }
    for hdr_fmt in PixelFormat::HDR_PREFERRED_ORDER {
        if !hdr_fmt.supports_dimensions(width, height) {
            continue;
        }
        let fourcc = hdr_fmt.to_fourcc();
        if let Some(offer) = offers.iter().find(|o| o.fourcc == fourcc) {
            ordered.push((hdr_fmt, offer.modifiers.as_slice()));
        }
    }
    ordered
}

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

    for (pixel_fmt, modifiers) in ordered_dmabuf_offers(&cfg.dmabuf_formats, cfg.width, cfg.height)
    {
        pods.push(video.dmabuf(pixel_fmt, modifiers, true)?);
    }

    pods.push(video.shm(&cfg.shm_formats)?);
    Ok(pods)
}

pub fn build_stream_format_pods(cfg: &StreamConfig) -> Result<Vec<Vec<u8>>, PwError> {
    if stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
        return build_video_format_pods(cfg);
    }
    let mut shm_only = cfg.clone();
    shm_only.dmabuf_formats.clear();
    build_video_format_pods(&shm_only)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatNegotiationAction {
    UpdateEnumFormat {
        chosen_modifier: Option<u64>,
        format_pods: Vec<Vec<u8>>,
    },
    AnnounceBuffers {
        allocation: BufferAllocationKind,
        param_pods: Vec<Vec<u8>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProbedModifierCache {
    format: PixelFormat,
    width: u32,
    height: u32,
    modifier: u64,
    plane_count: usize,
}

fn allows_implicit_modifier(modifiers: &[u64]) -> bool {
    modifiers.is_empty() || modifiers.contains(&DRM_FORMAT_MOD_INVALID)
}

#[must_use]
pub fn candidate_modifiers_for_probe(offer_mods: &[u64], negotiated_mods: &[u64]) -> Vec<u64> {
    let mut candidates = intersect_modifiers(offer_mods, negotiated_mods);
    if allows_implicit_modifier(offer_mods)
        && allows_implicit_modifier(negotiated_mods)
        && !candidates.contains(&DRM_FORMAT_MOD_INVALID)
    {
        candidates.push(DRM_FORMAT_MOD_INVALID);
    }
    candidates
}

#[must_use]
pub const fn min_buffers_for_cursor_mode(cursor_mode: CursorMode) -> i32 {
    if matches!(cursor_mode, CursorMode::Metadata) {
        3
    } else {
        2
    }
}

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

    if allow_dmabuf
        && parsed.modifier.is_some()
        && !parsed
            .format
            .supports_dimensions(parsed.width, parsed.height)
    {
        let shm_pod = build_shm_fallback_pod(cfg, parsed.width, parsed.height)?;
        return Ok(FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: None,
            format_pods: vec![shm_pod],
        });
    }

    let (is_dmabuf, allocation) = match parsed.modifier {
        Some(modifier) if allow_dmabuf => (true, BufferAllocationKind::Dmabuf { modifier }),
        _ => (false, BufferAllocationKind::MemFd),
    };
    let blocks = if is_dmabuf {
        parsed.format.plane_count()
    } else {
        1
    };

    let param_pods = build_announce_param_pods(cfg, parsed, is_dmabuf, slot_count, blocks, false)?;

    Ok(FormatNegotiationAction::AnnounceBuffers {
        allocation,
        param_pods,
    })
}

fn resolve_format_negotiation_with_backend(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    stream_flags: StreamFlags,
    slot_count: i32,
    include_sync_timeline: bool,
    cached_probe: Option<ProbedModifierCache>,
    allocator: &mut dyn DmabufAllocatorBackend,
) -> Result<(FormatNegotiationAction, Option<ProbedModifierCache>), PwError> {
    let allow_dmabuf = stream_flags_support_dmabuf(stream_flags);
    if parsed.modifier_fixation_required {
        return fixate_offer_with_probe(cfg, parsed, allow_dmabuf, allocator);
    }

    let Some(modifier) = parsed.modifier.filter(|_| allow_dmabuf) else {
        let param_pods =
            build_announce_param_pods(cfg, parsed, false, slot_count, 1, include_sync_timeline)?;
        return Ok((
            FormatNegotiationAction::AnnounceBuffers {
                allocation: BufferAllocationKind::MemFd,
                param_pods,
            },
            None,
        ));
    };

    if !parsed
        .format
        .supports_dimensions(parsed.width, parsed.height)
    {
        let shm_pod = build_shm_fallback_pod(cfg, parsed.width, parsed.height)?;
        return Ok((
            FormatNegotiationAction::UpdateEnumFormat {
                chosen_modifier: None,
                format_pods: vec![shm_pod],
            },
            None,
        ));
    }

    let probed = match cached_probe.filter(|c| {
        c.format == parsed.format
            && c.width == parsed.width
            && c.height == parsed.height
            && c.modifier == modifier
    }) {
        Some(hit) => hit,
        None => {
            match allocator.probe_modifier(parsed.width, parsed.height, parsed.format, &[modifier])
            {
                Ok((actual_modifier, plane_count)) => ProbedModifierCache {
                    format: parsed.format,
                    width: parsed.width,
                    height: parsed.height,
                    modifier: actual_modifier,
                    plane_count: plane_count.max(parsed.format.plane_count()),
                },
                Err(err) => {
                    debug!(
                        format = ?parsed.format,
                        modifier,
                        error = %err,
                        "GBM modifier probe failed on finalized format; falling back to MemFd"
                    );
                    let shm_pod = build_shm_fallback_pod(cfg, parsed.width, parsed.height)?;
                    return Ok((
                        FormatNegotiationAction::UpdateEnumFormat {
                            chosen_modifier: None,
                            format_pods: vec![shm_pod],
                        },
                        None,
                    ));
                }
            }
        }
    };

    let param_pods = build_announce_param_pods(
        cfg,
        parsed,
        true,
        slot_count,
        probed.plane_count.max(parsed.format.plane_count()),
        include_sync_timeline,
    )?;
    Ok((
        FormatNegotiationAction::AnnounceBuffers {
            allocation: BufferAllocationKind::Dmabuf {
                modifier: probed.modifier,
            },
            param_pods,
        },
        Some(probed),
    ))
}

fn build_announce_param_pods(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    is_dmabuf: bool,
    slot_count: i32,
    blocks: usize,
    include_sync_timeline: bool,
) -> Result<Vec<Vec<u8>>, PwError> {
    let min_buffers = min_buffers_for_cursor_mode(cfg.cursor_mode);
    let mut param_pods = Vec::new();
    param_pods.push(build_param_buffers_pod_with_layout(
        parsed.width,
        parsed.height,
        parsed.format,
        is_dmabuf,
        slot_count,
        blocks,
        min_buffers,
    )?);
    param_pods.extend(build_param_meta_pods_with_sync(
        cfg.cursor_mode,
        include_sync_timeline,
    )?);
    Ok(param_pods)
}

fn build_shm_fallback_pod(cfg: &StreamConfig, width: u32, height: u32) -> Result<Vec<u8>, PwError> {
    if width == 0 || height == 0 {
        return Err(PwError::Pool(PoolError::InvalidGeometry {
            width,
            height,
            reason: "fixated format dimensions must be non-zero",
        }));
    }
    let video = VideoOffer {
        size: Rectangle { width, height },
        fr_props: framerate_properties(cfg.effective_max_refresh_hz()),
    };
    video.shm(&cfg.shm_formats)
}

fn fixate_offer_with_probe(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    allow_dmabuf: bool,
    allocator: &mut dyn DmabufAllocatorBackend,
) -> Result<(FormatNegotiationAction, Option<ProbedModifierCache>), PwError> {
    let shm_pod = build_shm_fallback_pod(cfg, parsed.width, parsed.height)?;
    if !allow_dmabuf
        || !parsed
            .format
            .supports_dimensions(parsed.width, parsed.height)
    {
        return Ok((
            FormatNegotiationAction::UpdateEnumFormat {
                chosen_modifier: None,
                format_pods: vec![shm_pod],
            },
            None,
        ));
    }

    let fourcc = parsed.format.to_fourcc();
    let candidates = cfg
        .dmabuf_formats
        .iter()
        .find(|offer| offer.fourcc == fourcc)
        .map(|offer| candidate_modifiers_for_probe(&offer.modifiers, &parsed.modifiers))
        .unwrap_or_default();

    let probe_result = (!candidates.is_empty())
        .then(|| allocator.probe_modifier(parsed.width, parsed.height, parsed.format, &candidates));

    match probe_result {
        Some(Ok((chosen_modifier, plane_count))) => {
            let video = VideoOffer {
                size: Rectangle {
                    width: parsed.width,
                    height: parsed.height,
                },
                fr_props: framerate_properties(cfg.effective_max_refresh_hz()),
            };
            let dmabuf_pod = video.dmabuf(parsed.format, &[chosen_modifier], false)?;
            Ok((
                FormatNegotiationAction::UpdateEnumFormat {
                    chosen_modifier: Some(chosen_modifier),
                    format_pods: vec![dmabuf_pod, shm_pod],
                },
                Some(ProbedModifierCache {
                    format: parsed.format,
                    width: parsed.width,
                    height: parsed.height,
                    modifier: chosen_modifier,
                    plane_count: plane_count.max(parsed.format.plane_count()),
                }),
            ))
        }
        Some(Err(err)) => {
            debug!(
                format = ?parsed.format,
                error = %err,
                "GBM modifier probe failed during fixation; falling back to MemFd"
            );
            Ok((
                FormatNegotiationAction::UpdateEnumFormat {
                    chosen_modifier: None,
                    format_pods: vec![shm_pod],
                },
                None,
            ))
        }
        None => Ok((
            FormatNegotiationAction::UpdateEnumFormat {
                chosen_modifier: None,
                format_pods: vec![shm_pod],
            },
            None,
        )),
    }
}

fn fixate_offer(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    allow_dmabuf: bool,
) -> Result<FormatNegotiationAction, PwError> {
    if allow_dmabuf
        && parsed
            .format
            .supports_dimensions(parsed.width, parsed.height)
    {
        let (chosen_modifier, format_pods) = build_fixated_format_pods(cfg, parsed)?;
        return Ok(FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier,
            format_pods,
        });
    }
    let shm_pod = build_shm_fallback_pod(cfg, parsed.width, parsed.height)?;
    Ok(FormatNegotiationAction::UpdateEnumFormat {
        chosen_modifier: None,
        format_pods: vec![shm_pod],
    })
}

pub fn build_fixated_format_pods(
    cfg: &StreamConfig,
    negotiated: &ParsedVideoFormat,
) -> Result<(Option<u64>, Vec<Vec<u8>>), PwError> {
    let shm_pod = build_shm_fallback_pod(cfg, negotiated.width, negotiated.height)?;
    let video = VideoOffer {
        size: Rectangle {
            width: negotiated.width,
            height: negotiated.height,
        },
        fr_props: framerate_properties(cfg.effective_max_refresh_hz()),
    };
    let fourcc = negotiated.format.to_fourcc();

    let chosen_modifier = negotiated
        .format
        .supports_dimensions(negotiated.width, negotiated.height)
        .then(|| {
            cfg.dmabuf_formats
                .iter()
                .find(|offer| offer.fourcc == fourcc)
                .and_then(|offer| {
                    intersect_modifiers(&offer.modifiers, &negotiated.modifiers)
                        .into_iter()
                        .next()
                })
        })
        .flatten();

    let mut pods = Vec::with_capacity(2);
    if let Some(modifier) = chosen_modifier {
        pods.push(video.dmabuf(negotiated.format, &[modifier], false)?);
    }
    pods.push(shm_pod);

    Ok((chosen_modifier, pods))
}

mod parse;
pub use parse::parse_video_format_pod;

pub fn build_param_buffers_pod(
    width: u32,
    height: u32,
    format: PixelFormat,
    is_dmabuf: bool,
    slot_count: i32,
) -> Result<Vec<u8>, PwError> {
    let blocks = if is_dmabuf { format.plane_count() } else { 1 };
    build_param_buffers_pod_with_layout(width, height, format, is_dmabuf, slot_count, blocks, 2)
}

pub fn build_param_buffers_pod_with_layout(
    width: u32,
    height: u32,
    format: PixelFormat,
    is_dmabuf: bool,
    slot_count: i32,
    blocks: usize,
    min_buffers: i32,
) -> Result<Vec<u8>, PwError> {
    let geom = compute_frame_geometry(width, height, format)?;
    build_param_buffers_pod_for_geometry(geom, is_dmabuf, slot_count, blocks, min_buffers)
}

pub fn build_param_buffers_pod_for_geometry(
    geom: FrameGeometry,
    is_dmabuf: bool,
    slot_count: i32,
    blocks: usize,
    min_buffers: i32,
) -> Result<Vec<u8>, PwError> {
    let min_clamped = min_buffers.clamp(2, 8);
    let default_buffers = slot_count.clamp(min_clamped, 8);
    let effective_blocks = blocks
        .max(geom.plane_count)
        .clamp(1, crate::dmabuf_pool::MAX_DMABUF_PLANES);
    let blocks_i32 = i32::try_from(effective_blocks).unwrap_or(1);
    let data_type_mask: i32 = if is_dmabuf {
        1_i32 << DataType::DmaBuf.as_raw()
    } else {
        1_i32 << DataType::MemFd.as_raw()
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
                        min: min_clamped,
                        max: 8,
                    },
                ))),
            ),
            Property::new(spa_sys::SPA_PARAM_BUFFERS_blocks, Value::Int(blocks_i32)),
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
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Flags {
                        default: data_type_mask,
                        flags: vec![data_type_mask],
                    },
                ))),
            ),
        ],
    };

    serialize_pod_object(&obj)
}

pub fn build_param_meta_pods(cursor_mode: CursorMode) -> Result<Vec<Vec<u8>>, PwError> {
    build_param_meta_pods_with_sync(cursor_mode, false)
}

pub fn build_param_meta_pods_with_sync(
    cursor_mode: CursorMode,
    include_sync_timeline: bool,
) -> Result<Vec<Vec<u8>>, PwError> {
    let mut pods = Vec::with_capacity(4);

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

    if include_sync_timeline {
        let timeline_size = i32::try_from(size_of::<ffi::SpaMetaSyncTimeline>()).unwrap_or(24);
        let timeline_obj = Object {
            type_: SpaTypes::ObjectParamMeta.as_raw(),
            id: ParamType::Meta.as_raw(),
            properties: vec![
                Property::new(
                    spa_sys::SPA_PARAM_META_type,
                    Value::Id(Id(ffi::SPA_META_SYNC_TIMELINE)),
                ),
                Property::new(spa_sys::SPA_PARAM_META_size, Value::Int(timeline_size)),
            ],
        };
        pods.push(serialize_pod_object(&timeline_obj)?);
    }

    Ok(pods)
}

#[derive(Debug)]
pub enum PwFramePayload {
    Slot {
        slot_id: u64,
    },
    MemFd {
        fd: OwnedFd,
        byte_size: usize,
    },
    DmaBuf {
        fd: OwnedFd,
        offset: u32,
        byte_size: usize,
    },
    Pixels(Vec<u8>),
}

#[derive(Debug)]
pub struct PwVideoFrame {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub payload: PwFramePayload,
    pub pool_generation: u64,
    pub slot_index: usize,
    pub pts_ns: i64,
    pub damage: Vec<DamageRect>,
    pub cursor: Option<CursorState>,
}

#[derive(Debug)]
pub enum PwCommand {
    CreateStream {
        config: StreamConfig,
        event_tx: mpsc::UnboundedSender<PwStreamEvent>,
    },
    UpdateParams {
        stream_id: u64,
        config: StreamConfig,
    },
    PushFrame {
        stream_id: u64,
        frame: PwVideoFrame,
    },
    PushCursorUpdate {
        stream_id: u64,
        cursor: CursorState,
    },
    SlotReturnedUnused {
        stream_id: u64,
        pool_generation: u64,
        slot_id: u64,
        retry_lease: bool,
    },
    DestroyStream {
        stream_id: u64,
    },
    Shutdown,
}

#[derive(Debug)]
pub enum PwStreamEvent {
    NodeIdAssigned {
        stream_id: u64,
        node_id: u32,
    },
    PacingChanged {
        stream_id: u64,
        pacing: CapturePacing,
    },
    FormatNegotiated {
        stream_id: u64,
        format: ParsedVideoFormat,
        allocation: BufferAllocationKind,
    },
    BufferAdded {
        stream_id: u64,
        pool_generation: u64,
        slot_id: u64,
        buffer: PwBufferExport,
    },
    BufferRemoved {
        stream_id: u64,
        pool_generation: u64,
        slot_id: u64,
    },
    SlotLeased {
        stream_id: u64,
        pool_generation: u64,
        slot_id: u64,
    },
    FrameConsumed {
        stream_id: u64,
        pool_generation: u64,
        slot_index: usize,
    },
    Error {
        stream_id: u64,
        message: String,
    },
    Destroyed {
        stream_id: u64,
    },
}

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

    pub fn send(&self, cmd: PwCommand) -> Result<(), PwError> {
        self.cmd_tx.send(cmd).map_err(|_| PwError::EngineStopped)
    }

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

enum StreamAllocator {
    Gbm(GbmAllocator),
    #[cfg(test)]
    Custom(Box<dyn DmabufAllocatorBackend>),
}

impl StreamAllocator {
    fn ensure_device(&mut self, dev_t: Option<u64>) -> Result<(), PoolError> {
        if let (Self::Gbm(gbm), Some(dev_t)) = (self, dev_t) {
            gbm.set_device(dev_t)?;
        }
        Ok(())
    }

    fn as_backend_mut(&mut self) -> &mut dyn DmabufAllocatorBackend {
        match self {
            Self::Gbm(gbm) => gbm,
            #[cfg(test)]
            Self::Custom(custom) => custom.as_mut(),
        }
    }
}

struct SharedStreamState {
    stream_id: u64,
    config: StreamConfig,
    lifecycle: StreamStateMachine,
    negotiated: Option<ParsedVideoFormat>,
    allocation: Option<BufferAllocationKind>,
    probed_modifier: Option<ProbedModifierCache>,
    pool_generation: u64,
    allocator: StreamAllocator,
    slots: slots::SlotTable,
    raw_ptrs: HashMap<u64, NonNull<pw_sys::pw_buffer>>,
    seq: u64,
    event_tx: mpsc::UnboundedSender<PwStreamEvent>,
}

type ListenerState = Rc<RefCell<SharedStreamState>>;

#[derive(Clone)]
struct ActivePwStream {
    stream: StreamRc,
    _listener: Rc<StreamListener<ListenerState>>,
    shared: ListenerState,
}

impl ActivePwStream {
    fn destroy(self) {
        let _ = self.stream.disconnect();
        let (stream_id, pacing, event_tx) = {
            let mut shared = self.shared.borrow_mut();
            shared.negotiated = None;
            shared.allocation = None;
            shared.probed_modifier = None;
            shared.raw_ptrs.clear();
            shared.slots.clear();
            let transition = shared.lifecycle.mark_destroyed();
            (
                shared.stream_id,
                transition.pacing_change,
                shared.event_tx.clone(),
            )
        };
        if let Some(pacing) = pacing {
            let _ = event_tx.send(PwStreamEvent::PacingChanged { stream_id, pacing });
        }
        let _ = event_tx.send(PwStreamEvent::Destroyed { stream_id });
    }
}

fn clone_active_stream(
    streams: &Rc<RefCell<HashMap<u64, ActivePwStream>>>,
    stream_id: u64,
) -> Option<(StreamRc, ListenerState)> {
    let map = streams.borrow();
    map.get(&stream_id)
        .map(|active| (active.stream.clone(), Rc::clone(&active.shared)))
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
            handle_create_stream(&core, &streams_for_cb, config, event_tx);
        }
        PwCommand::UpdateParams { stream_id, config } => {
            handle_update_params(&streams_for_cb, stream_id, config);
        }
        PwCommand::PushFrame { stream_id, frame } => {
            handle_push_frame(&streams_for_cb, stream_id, frame);
        }
        PwCommand::PushCursorUpdate { stream_id, cursor } => {
            handle_push_cursor_update(&streams_for_cb, stream_id, cursor);
        }
        PwCommand::SlotReturnedUnused {
            stream_id,
            pool_generation,
            slot_id,
            retry_lease,
        } => {
            handle_slot_returned_unused(
                &streams_for_cb,
                stream_id,
                pool_generation,
                slot_id,
                retry_lease,
            );
        }
        PwCommand::DestroyStream { stream_id } => {
            let removed = streams_for_cb.borrow_mut().remove(&stream_id);
            if let Some(active) = removed {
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
    streams: &Rc<RefCell<HashMap<u64, ActivePwStream>>>,
    config: StreamConfig,
    event_tx: mpsc::UnboundedSender<PwStreamEvent>,
) {
    let stream_id = config.stream_id;
    let existing = streams.borrow_mut().remove(&stream_id);
    if let Some(active) = existing {
        active.destroy();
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
        config.dmabuf_device = None;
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
        StreamAllocator::Gbm(GbmAllocator::new()),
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

    streams.borrow_mut().insert(
        stream_id,
        ActivePwStream {
            stream: stream.clone(),
            _listener: Rc::new(listener),
            shared,
        },
    );

    let mut pod_refs: Vec<&Pod> = format_pods
        .iter()
        .filter_map(|bytes| Pod::from_bytes(bytes))
        .collect();
    if let Err(err) = stream.connect(Direction::Output, None, STREAM_CONNECT_FLAGS, &mut pod_refs) {
        let _ = streams.borrow_mut().remove(&stream_id);
        let _ = event_tx.send(PwStreamEvent::Error {
            stream_id,
            message: format!("pw_stream_connect failed: {err}"),
        });
    }
}

impl SharedStreamState {
    fn new(
        config: StreamConfig,
        event_tx: mpsc::UnboundedSender<PwStreamEvent>,
        allocator: StreamAllocator,
    ) -> Self {
        Self {
            stream_id: config.stream_id,
            config,
            lifecycle: StreamStateMachine::new(),
            negotiated: None,
            allocation: None,
            probed_modifier: None,
            pool_generation: 0,
            allocator,
            slots: slots::SlotTable::new(),
            raw_ptrs: HashMap::new(),
            seq: 0,
            event_tx,
        }
    }

    fn is_streaming(&self) -> bool {
        matches!(self.lifecycle.state(), StreamLifecycle::Streaming { .. })
    }

    fn can_lease_slot(&self) -> bool {
        self.is_streaming() && self.slots.can_lease()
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
        .add_buffer(add_buffer)
        .remove_buffer(remove_buffer)
        .process(process)
        .register()
}

fn state_changed(
    stream_ref: &Stream,
    user_data: &mut ListenerState,
    _old: StreamState,
    new_state: StreamState,
) {
    let became_streaming = matches!(new_state, StreamState::Streaming);
    let (stream_id, event_tx, assigned_node_id, pacing_change, err_msg) = {
        let mut st = user_data.borrow_mut();
        let node_id = stream_ref.node_id();
        let transition = st.lifecycle.on_pw_state_changed(&new_state, node_id);
        let err_msg = match new_state {
            StreamState::Error(msg) => Some(msg),
            _ => None,
        };
        (
            st.stream_id,
            st.event_tx.clone(),
            transition.assigned_node_id,
            transition.pacing_change,
            err_msg,
        )
    };
    if let Some(node_id) = assigned_node_id {
        let _ = event_tx.send(PwStreamEvent::NodeIdAssigned { stream_id, node_id });
    }
    if let Some(pacing) = pacing_change {
        let _ = event_tx.send(PwStreamEvent::PacingChanged { stream_id, pacing });
    }
    if let Some(message) = err_msg {
        let _ = event_tx.send(PwStreamEvent::Error { stream_id, message });
    }
    if became_streaming {
        try_lease_next_slot(stream_ref, user_data);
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
        let mut st = user_data.borrow_mut();
        st.negotiated = None;
        st.allocation = None;
        st.probed_modifier = None;
        return;
    };
    let parsed = match parse_video_format_pod(pod) {
        Ok(p) => p,
        Err(err) => {
            warn!(error = %err, "ignoring unparseable SPA_PARAM_Format pod");
            return;
        }
    };

    // Only advertise SPA_META_SyncTimeline once SPA_DATA_SyncObj timeline fds are attached.
    let include_sync = false;
    let default_slots = i32::try_from(DEFAULT_POOL_SLOTS).unwrap_or(4);

    let (stream_id, event_tx, resolved) = {
        let mut st = user_data.borrow_mut();
        let cfg_snapshot = st.config.clone();
        let cached = st.probed_modifier;
        if stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS)
            && cfg_snapshot.dmabuf_device.is_some()
            && let Err(err) = st.allocator.ensure_device(cfg_snapshot.dmabuf_device)
        {
            warn!(
                stream_id = st.stream_id,
                dev_t = ?cfg_snapshot.dmabuf_device,
                error = %err,
                "failed to open DRM render node for GBM allocation; falling back to MemFd"
            );
        }
        let result = resolve_format_negotiation_with_backend(
            &cfg_snapshot,
            &parsed,
            STREAM_CONNECT_FLAGS,
            default_slots,
            include_sync,
            cached,
            st.allocator.as_backend_mut(),
        );
        match result {
            Ok((action, next_probe)) => {
                st.probed_modifier = next_probe;
                if let FormatNegotiationAction::AnnounceBuffers { allocation, .. } = &action {
                    st.negotiated = Some(parsed.clone());
                    st.allocation = Some(*allocation);
                    st.pool_generation = st.pool_generation.saturating_add(1).max(1);
                }
                (st.stream_id, st.event_tx.clone(), action)
            }
            Err(err) => {
                warn!(
                    stream_id = st.stream_id,
                    error = %err,
                    "failed to resolve negotiated PipeWire format parameters"
                );
                return;
            }
        }
    };

    match resolved {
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

fn add_buffer(
    _stream_ref: &Stream,
    user_data: &mut ListenerState,
    buffer_ptr: *mut pw_sys::pw_buffer,
) {
    let Some(raw) = NonNull::new(buffer_ptr) else {
        return;
    };
    let added = {
        let mut st = user_data.borrow_mut();
        let (Some(negotiated), Some(allocation)) = (st.negotiated.clone(), st.allocation) else {
            ffi::invalidate_slot_data(raw);
            warn!(
                stream_id = st.stream_id,
                "PipeWire invoked add_buffer before format negotiation completed"
            );
            return;
        };
        let slot_hint = st
            .pool_generation
            .saturating_mul(16)
            .saturating_add(u64::try_from(st.raw_ptrs.len()).unwrap_or(0));
        let backing = match slots::allocate_slot_backing(
            st.allocator.as_backend_mut(),
            negotiated.width,
            negotiated.height,
            negotiated.format,
            allocation,
            slot_hint,
        ) {
            Ok(b) => b,
            Err(err) => {
                ffi::invalidate_slot_data(raw);
                warn!(
                    stream_id = st.stream_id,
                    ?allocation,
                    error = %err,
                    "failed to allocate backing buffer in add_buffer"
                );
                return;
            }
        };
        let export = match backing.export_for_wayland() {
            Ok(exp) => exp,
            Err(err) => {
                ffi::invalidate_slot_data(raw);
                warn!(
                    stream_id = st.stream_id,
                    error = %err,
                    "failed to export allocated buffer fds for Wayland import"
                );
                return;
            }
        };
        let (populated, has_cursor_meta) = ffi::populate_slot_data(raw, &backing);
        if !populated {
            ffi::invalidate_slot_data(raw);
            warn!(
                stream_id = st.stream_id,
                "failed to populate PipeWire spa_data planes in add_buffer"
            );
            return;
        }
        let pool_generation = st.pool_generation;
        let slot_id = st.slots.insert(
            pool_generation,
            raw.as_ptr().addr(),
            backing,
            has_cursor_meta,
        );
        st.raw_ptrs.insert(slot_id, raw);
        (
            st.stream_id,
            st.event_tx.clone(),
            pool_generation,
            slot_id,
            export,
        )
    };
    let (stream_id, event_tx, pool_generation, slot_id, buffer) = added;
    let _ = event_tx.send(PwStreamEvent::BufferAdded {
        stream_id,
        pool_generation,
        slot_id,
        buffer,
    });
}

fn remove_buffer(
    _stream_ref: &Stream,
    user_data: &mut ListenerState,
    buffer_ptr: *mut pw_sys::pw_buffer,
) {
    let Some(raw) = NonNull::new(buffer_ptr) else {
        return;
    };
    ffi::invalidate_slot_data(raw);
    let removed = {
        let mut st = user_data.borrow_mut();
        let Some(entry) = st.slots.remove_by_raw_ptr(raw.as_ptr().addr()) else {
            return;
        };
        st.raw_ptrs.remove(&entry.slot_id);
        let pool_generation = entry.pool_generation;
        let slot_id = entry.slot_id;
        drop(entry);
        (st.stream_id, st.event_tx.clone(), pool_generation, slot_id)
    };
    let (stream_id, event_tx, pool_generation, slot_id) = removed;
    let _ = event_tx.send(PwStreamEvent::BufferRemoved {
        stream_id,
        pool_generation,
        slot_id,
    });
}

fn process(stream_ref: &Stream, user_data: &mut ListenerState) {
    try_lease_next_slot(stream_ref, user_data);
}

fn try_lease_next_slot(stream_ref: &Stream, shared: &ListenerState) {
    const MAX_BOUNCE_ATTEMPTS: usize = 8;
    for _ in 0..MAX_BOUNCE_ATTEMPTS {
        let eligible = shared.borrow().can_lease_slot();
        if !eligible {
            return;
        }
        let Some(raw) = ffi::stream_dequeue_raw_buffer(stream_ref) else {
            return;
        };
        let leased = {
            let mut st = shared.borrow_mut();
            if st.is_streaming()
                && let Some((pool_generation, slot_id)) =
                    st.slots.try_mark_leased(raw.as_ptr().addr())
            {
                Ok((st.stream_id, st.event_tx.clone(), pool_generation, slot_id))
            } else {
                ffi::mark_all_planes_empty(raw);
                Err(())
            }
        };
        match leased {
            Ok((stream_id, event_tx, pool_generation, slot_id)) => {
                let _ = event_tx.send(PwStreamEvent::SlotLeased {
                    stream_id,
                    pool_generation,
                    slot_id,
                });
                return;
            }
            Err(()) => {
                ffi::stream_queue_raw_buffer(stream_ref, raw);
            }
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

fn handle_update_params(
    streams: &Rc<RefCell<HashMap<u64, ActivePwStream>>>,
    stream_id: u64,
    mut config: StreamConfig,
) {
    let Some((stream, shared)) = clone_active_stream(streams, stream_id) else {
        return;
    };
    if !stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS) {
        config.dmabuf_formats.clear();
        config.dmabuf_device = None;
    }
    let format_pods = match build_stream_format_pods(&config) {
        Ok(pods) => pods,
        Err(err) => {
            warn!(stream_id, error = %err, "failed to rebuild format pods on UpdateParams");
            return;
        }
    };
    {
        let mut st = shared.borrow_mut();
        st.config = config;
        st.probed_modifier = None;
    }
    let mut pod_refs: Vec<&Pod> = format_pods
        .iter()
        .filter_map(|bytes| Pod::from_bytes(bytes))
        .collect();
    if let Err(err) = stream.update_params(&mut pod_refs) {
        warn!(stream_id, error = %err, "pw_stream_update_params failed on resize");
    }
}

fn handle_push_cursor_update(
    streams: &Rc<RefCell<HashMap<u64, ActivePwStream>>>,
    stream_id: u64,
    cursor: CursorState,
) {
    let Some((stream, shared)) = clone_active_stream(streams, stream_id) else {
        return;
    };
    let can_send = {
        let st = shared.borrow();
        st.is_streaming() && st.slots.any_cursor_meta()
    };
    if !can_send {
        return;
    }
    let Some(raw) = ffi::stream_dequeue_raw_buffer(&stream) else {
        return;
    };
    let wrote_cursor = {
        let mut st = shared.borrow_mut();
        let owns_pw_slot = st
            .slots
            .find_by_raw_ptr(raw.as_ptr().addr())
            .is_some_and(|e| e.ownership == slots::SlotOwnership::PipeWireOwned);
        ffi::mark_all_planes_empty(raw);
        if owns_pw_slot && ffi::buffer_has_cursor_meta(raw) {
            st.seq = st.seq.saturating_add(1);
            let seq = st.seq;
            ffi::write_buffer_metas(raw, -1, seq, &[], Some(&cursor));
            true
        } else {
            false
        }
    };
    ffi::stream_queue_raw_buffer(&stream, raw);
    if wrote_cursor && ffi::stream_is_driving(&stream) {
        ffi::stream_trigger_process(&stream);
    }
}

fn handle_slot_returned_unused(
    streams: &Rc<RefCell<HashMap<u64, ActivePwStream>>>,
    stream_id: u64,
    pool_generation: u64,
    slot_id: u64,
    retry_lease: bool,
) {
    let Some((stream, shared)) = clone_active_stream(streams, stream_id) else {
        return;
    };
    let raw = {
        let mut st = shared.borrow_mut();
        if st.slots.mark_returned(pool_generation, slot_id).is_none() {
            return;
        }
        let Some(raw) = st.raw_ptrs.get(&slot_id).copied() else {
            return;
        };
        ffi::mark_all_planes_empty(raw);
        raw
    };
    ffi::stream_queue_raw_buffer(&stream, raw);
    if retry_lease {
        try_lease_next_slot(&stream, &shared);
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
        PwFramePayload::Slot { .. } | PwFramePayload::DmaBuf { .. } => None,
    }
}

fn handle_push_frame(
    streams: &Rc<RefCell<HashMap<u64, ActivePwStream>>>,
    stream_id: u64,
    frame: PwVideoFrame,
) {
    let Some((stream, shared)) = clone_active_stream(streams, stream_id) else {
        return;
    };
    if let PwFramePayload::Slot { slot_id } = frame.payload {
        push_leased_slot_frame(&stream, &shared, slot_id, &frame);
        return;
    }
    push_legacy_frame(&stream, &shared, stream_id, frame);
}

fn push_leased_slot_frame(
    stream: &StreamRc,
    shared: &ListenerState,
    slot_id: u64,
    frame: &PwVideoFrame,
) {
    let raw = {
        let mut st = shared.borrow_mut();
        let Some(raw) = st.raw_ptrs.get(&slot_id).copied() else {
            return;
        };
        if st
            .slots
            .mark_returned(frame.pool_generation, slot_id)
            .is_none()
        {
            return;
        }
        let Some(entry) = st.slots.find_by_slot_id_mut(frame.pool_generation, slot_id) else {
            return;
        };
        ffi::mark_all_planes_populated(raw, &entry.backing);
        st.seq = st.seq.saturating_add(1);
        let seq = st.seq;
        let damage = effective_damage_rects(&frame.damage, frame.width, frame.height);
        ffi::write_buffer_metas(raw, frame.pts_ns, seq, &damage, frame.cursor.as_ref());
        raw
    };
    ffi::stream_queue_raw_buffer(stream, raw);
    if ffi::stream_is_driving(stream) {
        ffi::stream_trigger_process(stream);
    }
    try_lease_next_slot(stream, shared);
}

fn push_legacy_frame(
    stream: &StreamRc,
    shared: &ListenerState,
    stream_id: u64,
    frame: PwVideoFrame,
) {
    let Some(raw) = ffi::stream_dequeue_raw_buffer(stream) else {
        let event_tx = shared.borrow().event_tx.clone();
        let _ = event_tx.send(PwStreamEvent::FrameConsumed {
            stream_id,
            pool_generation: frame.pool_generation,
            slot_index: frame.slot_index,
        });
        return;
    };

    let (seq, event_tx) = {
        let mut st = shared.borrow_mut();
        st.seq = st.seq.saturating_add(1);
        (st.seq, st.event_tx.clone())
    };

    let stride_i32 = i32::try_from(frame.stride).unwrap_or(i32::MAX);
    let populated = extract_frame_bytes(&frame.payload)
        .is_some_and(|bytes| ffi::populate_legacy_mem_plane(raw, &bytes, stride_i32));

    if populated {
        let damage = effective_damage_rects(&frame.damage, frame.width, frame.height);
        ffi::write_buffer_metas(raw, frame.pts_ns, seq, &damage, frame.cursor.as_ref());
    } else {
        ffi::mark_primary_plane_corrupted(raw);
    }

    ffi::stream_queue_raw_buffer(stream, raw);
    let _ = event_tx.send(PwStreamEvent::FrameConsumed {
        stream_id,
        pool_generation: frame.pool_generation,
        slot_index: frame.slot_index,
    });
    if ffi::stream_is_driving(stream) {
        ffi::stream_trigger_process(stream);
    }
}

mod ffi;
mod slots;

#[cfg(test)]
mod tests;
