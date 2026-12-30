// SPDX-License-Identifier: MIT

mod metadata;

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
    BUFFER_ALIGN_BYTES, CapturePacing, FormatNegotiationAction, MAX_DAMAGE_RECTS,
    MAX_OUTSTANDING_LEASES, PW_ID_INVALID, ParsedVideoFormat, ProbedModifierCache,
    STREAM_CONNECT_FLAGS, StreamAllocator, StreamConfig, StreamLifecycle, StreamStateMachine,
    build_fixated_format_pods, build_param_buffers_pod_for_geometry,
    build_param_buffers_pod_with_layout, build_param_meta_pods, build_param_meta_pods_with_sync,
    build_stream_format_pods, build_stream_properties, build_video_format_pods,
    candidate_modifiers_for_probe, clamp_damage_rects, effective_damage_rects, ffi,
    min_buffers_for_cursor_mode, parse_pipewire_version, parse_video_format_pod,
    pipewire_library_version, resolve_format_negotiation, resolve_format_negotiation_with_backend,
    slots, stream_flags_support_dmabuf,
};
use crate::{
    dmabuf_pool::{
        AllocatedDmabuf, BufferAllocationKind, DEFAULT_POOL_SLOTS, DRM_FORMAT_ABGR2101010,
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12,
        DRM_FORMAT_P010, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DmabufAllocatorBackend,
        DmabufDescriptor, DmabufFormatOffer, DmabufPlane, PixelFormat, PoolError,
        compute_frame_geometry,
    },
    wayland_capture::{CursorMode, CursorState, DamageRect},
};
use pipewire::{spa::buffer::DataType, stream::StreamFlags};
use std::{io, ptr};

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
        dmabuf_device: Some(0xe280),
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

#[derive(Default)]
struct MockBackend {
    probe_result: Option<Result<(u64, usize), PoolError>>,
    probe_calls: Vec<Vec<u64>>,
    allocate_calls: usize,
}

impl DmabufAllocatorBackend for MockBackend {
    fn probe_modifier(
        &mut self,
        _width: u32,
        _height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        self.probe_calls.push(modifiers.to_vec());
        match self.probe_result.take() {
            Some(res) => res,
            None => Err(PoolError::GbmAllocation {
                format,
                modifier: modifiers.first().copied().unwrap_or(DRM_FORMAT_MOD_INVALID),
                source: io::Error::from_raw_os_error(libc::ENOTSUP),
            }),
        }
    }

    fn allocate(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifier: u64,
    ) -> Result<AllocatedDmabuf, PoolError> {
        self.allocate_calls += 1;
        let (read_end, _) = std::io::pipe().expect("create pipe");
        let desc = DmabufDescriptor {
            width,
            height,
            format,
            modifier,
            planes: vec![DmabufPlane {
                fd: read_end.into(),
                plane_idx: 0,
                offset: 0,
                stride: width * 4,
            }],
        };
        Ok(AllocatedDmabuf::new(
            desc,
            vec![width * height * 4],
            Box::new(()),
        ))
    }
}

#[test]
fn stream_properties_follow_portal_naming_convention() {
    let cfg = sample_stream_config();
    let props = build_stream_properties(&cfg);
    assert_eq!(props.get("media.type"), Some("Video"));
    assert_eq!(props.get("media.category"), Some("Capture"));
    assert_eq!(props.get("media.role"), Some("Screen"));
    assert_node_properties(&props);
}

fn assert_node_properties(props: &pipewire::properties::PropertiesBox) {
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

    let dmabuf_pod = Pod::from_bytes(&pods[0]).expect("valid DMA-BUF pod bytes");
    let parsed_dmabuf = parse_video_format_pod(dmabuf_pod).expect("parse DMA-BUF format pod");
    assert_video_geometry(&parsed_dmabuf);
    assert_eq!(parsed_dmabuf.modifier, Some(DRM_FORMAT_MOD_LINEAR));
    assert_eq!(
        parsed_dmabuf.modifiers,
        vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
    );
    assert!(parsed_dmabuf.modifier_fixation_required);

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
    let dont_fixate_flag = PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
    assert!(
        mod_prop
            .flags
            .contains(PropertyFlags::MANDATORY | dont_fixate_flag)
    );

    let (chosen_mod, fixated_pods) =
        build_fixated_format_pods(&cfg, &parsed_dmabuf).expect("build fixated pods");
    assert_eq!(chosen_mod, Some(DRM_FORMAT_MOD_LINEAR));
    assert_eq!(fixated_pods.len(), 2);
    let parsed_fixated = parse_video_format_pod(Pod::from_bytes(&fixated_pods[0]).expect("pod"))
        .expect("parse fixated pod");
    assert_eq!(parsed_fixated.modifier, Some(DRM_FORMAT_MOD_LINEAR));
    assert_eq!(parsed_fixated.modifiers, vec![DRM_FORMAT_MOD_LINEAR]);
    assert!(!parsed_fixated.modifier_fixation_required);

    let mut single_mod_cfg = sample_stream_config();
    single_mod_cfg.dmabuf_formats = vec![DmabufFormatOffer {
        fourcc: DRM_FORMAT_XRGB8888,
        modifiers: vec![DRM_FORMAT_MOD_LINEAR],
    }];
    let single_pods = build_video_format_pods(&single_mod_cfg).expect("single modifier pods");
    let parsed_single = parse_video_format_pod(Pod::from_bytes(&single_pods[0]).expect("pod"))
        .expect("parse single modifier pod");
    assert!(!parsed_single.modifier_fixation_required);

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

    let shm_pod = Pod::from_bytes(&pods[1]).expect("valid SHM pod bytes");
    let parsed_shm = parse_video_format_pod(shm_pod).expect("parse SHM format pod");
    assert_video_geometry(&parsed_shm);
    assert_eq!(parsed_shm.modifier, None);
    assert!(!parsed_shm.modifier_fixation_required);
}

fn assert_video_geometry(parsed: &ParsedVideoFormat) {
    assert_eq!(parsed.format, PixelFormat::Xrgb8888);
    assert_eq!((parsed.width, parsed.height), (1920, 1080));
}

#[test]
fn param_buffers_and_param_meta_pods_encode_expected_properties() {
    let buf_bytes = build_param_buffers_pod_with_layout(
        1280,
        720,
        PixelFormat::Argb8888,
        false,
        i32::try_from(DEFAULT_POOL_SLOTS).unwrap_or(4),
        1,
        min_buffers_for_cursor_mode(CursorMode::Metadata),
    )
    .expect("build ParamBuffers");
    let (_, Value::Object(buf_obj)) =
        PodDeserializer::deserialize_any_from(&buf_bytes).expect("parse ParamBuffers")
    else {
        panic!("expected SPA Object for ParamBuffers");
    };
    assert_eq!(buf_obj.type_, SpaTypes::ObjectParamBuffers.as_raw());
    assert_eq!(buf_obj.id, ParamType::Buffers.as_raw());
    assert_buffer_layout(
        &buf_obj,
        1280 * 4,
        4,
        3,
        1,
        1_i32 << DataType::MemFd.as_raw(),
    );

    let hidden_buf = build_param_buffers_pod_with_layout(
        1280,
        720,
        PixelFormat::Argb8888,
        true,
        4,
        2,
        min_buffers_for_cursor_mode(CursorMode::Hidden),
    )
    .expect("build DMA-BUF ParamBuffers");
    let (_, Value::Object(dmabuf_obj)) =
        PodDeserializer::deserialize_any_from(&hidden_buf).expect("parse DMA-BUF ParamBuffers")
    else {
        panic!("expected SPA Object for DMA-BUF ParamBuffers");
    };
    assert_buffer_layout(
        &dmabuf_obj,
        1280 * 4,
        4,
        2,
        2,
        1_i32 << DataType::DmaBuf.as_raw(),
    );

    let hidden_metas = build_param_meta_pods(CursorMode::Hidden).expect("hidden metas");
    assert_eq!(hidden_metas.len(), 2);

    let cursor_metas = build_param_meta_pods(CursorMode::Metadata).expect("cursor metas");
    assert_eq!(cursor_metas.len(), 3);
    assert_meta_type(&cursor_metas[2], spa_sys::SPA_META_Cursor);

    let sync_metas =
        build_param_meta_pods_with_sync(CursorMode::Metadata, true).expect("sync metas");
    assert_eq!(sync_metas.len(), 4);
    assert_meta_type(&sync_metas[3], ffi::SPA_META_SYNC_TIMELINE);
}

fn assert_meta_type(pod_bytes: &[u8], expected_type: u32) {
    let (_, Value::Object(Object { properties, .. })) =
        PodDeserializer::deserialize_any_from(pod_bytes).expect("parse ParamMeta")
    else {
        panic!("expected SPA Object for ParamMeta");
    };
    assert!(properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_META_type
            && p.value == Value::Id(pipewire::spa::utils::Id(expected_type))
    }));
}

fn assert_buffer_layout(
    buf_obj: &Object,
    expected_stride: i32,
    expected_default: i32,
    expected_min: i32,
    expected_blocks: i32,
    expected_data_type: i32,
) {
    assert!(buf_obj.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_align && p.value == Value::Int(BUFFER_ALIGN_BYTES)
    }));
    assert!(buf_obj.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_stride && p.value == Value::Int(expected_stride)
    }));
    assert!(buf_obj.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_blocks && p.value == Value::Int(expected_blocks)
    }));
    assert!(buf_obj.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_dataType
            && p.value
                == Value::Choice(pipewire::spa::pod::ChoiceValue::Int(
                    pipewire::spa::utils::Choice(
                        pipewire::spa::utils::ChoiceFlags::empty(),
                        pipewire::spa::utils::ChoiceEnum::Flags {
                            default: expected_data_type,
                            flags: vec![expected_data_type],
                        },
                    ),
                ))
    }));
    let buffers_prop = buf_obj
        .properties
        .iter()
        .find(|p| p.key == spa_sys::SPA_PARAM_BUFFERS_buffers)
        .expect("buffers property");
    assert_eq!(
        buffers_prop.value,
        Value::Choice(pipewire::spa::pod::ChoiceValue::Int(
            pipewire::spa::utils::Choice(
                pipewire::spa::utils::ChoiceFlags::empty(),
                pipewire::spa::utils::ChoiceEnum::Range {
                    default: expected_default,
                    min: expected_min,
                    max: 8,
                },
            )
        ))
    );
}

#[test]
fn stream_lifecycle_state_machine_emits_node_id_once_and_gates_pacing() {
    let mut sm = StreamStateMachine::new();
    assert_eq!(*sm.state(), StreamLifecycle::Created);
    assert_eq!(sm.pacing(), CapturePacing::Paused);
    assert_eq!(sm.node_id(), None);

    let t1 = sm.on_pw_state_changed(&StreamState::Connecting, PW_ID_INVALID);
    assert_eq!(t1.state, StreamLifecycle::Connecting);
    assert_eq!(t1.assigned_node_id, None);
    assert_eq!(t1.pacing_change, None);

    let t2 = sm.on_pw_state_changed(&StreamState::Paused, 77);
    assert_eq!(t2.state, StreamLifecycle::Paused { node_id: 77 });
    assert_eq!(t2.assigned_node_id, Some(77));
    assert_eq!(t2.pacing_change, None);

    let t3 = sm.on_pw_state_changed(&StreamState::Streaming, 77);
    assert_eq!(t3.state, StreamLifecycle::Streaming { node_id: 77 });
    assert_eq!(t3.assigned_node_id, None);
    assert_eq!(t3.pacing_change, Some(CapturePacing::Active));

    let t4 = sm.on_pw_state_changed(&StreamState::Paused, 77);
    assert_eq!(t4.state, StreamLifecycle::Paused { node_id: 77 });
    assert_eq!(t4.assigned_node_id, None);
    assert_eq!(t4.pacing_change, Some(CapturePacing::Paused));

    let _ = sm.on_pw_state_changed(&StreamState::Streaming, 77);
    let t5 = sm.mark_destroyed();
    assert_eq!(t5.state, StreamLifecycle::Destroyed);
    assert_eq!(t5.pacing_change, Some(CapturePacing::Paused));

    let t6 = sm.on_pw_state_changed(&StreamState::Streaming, 77);
    assert_eq!(t6.state, StreamLifecycle::Destroyed);
    assert_eq!(t6.pacing_change, None);
}

#[test]
fn shm_only_and_invalid_modifier_format_pods_and_error_pacing() {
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
fn stream_connection_flags_use_driver_and_alloc_buffers() {
    assert_eq!(
        STREAM_CONNECT_FLAGS,
        StreamFlags::DRIVER | StreamFlags::ALLOC_BUFFERS
    );
    assert!(stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS));
    assert!(!stream_flags_support_dmabuf(
        StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS
    ));
    assert!(!stream_flags_support_dmabuf(
        StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS | StreamFlags::ALLOC_BUFFERS
    ));
}

#[test]
fn stream_format_and_buffer_negotiation_advertise_dmabuf_and_memfd_fallback() {
    let cfg = sample_stream_config();
    let stream_pods = build_stream_format_pods(&cfg).expect("build stream format pods");
    assert_eq!(stream_pods.len(), 2);

    let dmabuf_pod = Pod::from_bytes(&stream_pods[0]).expect("valid DMA-BUF stream pod");
    let parsed_dmabuf = parse_video_format_pod(dmabuf_pod).expect("parse DMA-BUF stream pod");
    assert_eq!(parsed_dmabuf.format, PixelFormat::Xrgb8888);
    assert!(parsed_dmabuf.modifier_fixation_required);

    let shm_pod = Pod::from_bytes(&stream_pods[1]).expect("valid SHM fallback pod");
    let parsed_shm = parse_video_format_pod(shm_pod).expect("parse SHM fallback pod");
    assert_eq!(parsed_shm.modifier, None);

    let expected_memfd_mask: i32 = 1_i32 << DataType::MemFd.as_raw();
    let dmabuf_bit: i32 = 1_i32 << DataType::DmaBuf.as_raw();

    let shm_action = resolve_format_negotiation(&cfg, &parsed_shm, STREAM_CONNECT_FLAGS, 4)
        .expect("resolve MemFd fallback");
    let FormatNegotiationAction::AnnounceBuffers {
        allocation,
        param_pods,
    } = shm_action
    else {
        panic!("expected AnnounceBuffers");
    };
    assert_eq!(allocation, BufferAllocationKind::MemFd);
    let (_, Value::Object(buf_obj)) =
        PodDeserializer::deserialize_any_from(&param_pods[0]).expect("deserialize ParamBuffers")
    else {
        panic!("expected SPA Object");
    };
    assert_buffer_layout(&buf_obj, 1920 * 4, 4, 3, 1, expected_memfd_mask);

    let fixated_dmabuf = ParsedVideoFormat {
        modifier_fixation_required: false,
        modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        ..parsed_dmabuf
    };
    let alloc_action = resolve_format_negotiation(&cfg, &fixated_dmabuf, STREAM_CONNECT_FLAGS, 4)
        .expect("resolve ALLOC_BUFFERS DMA-BUF format");
    let FormatNegotiationAction::AnnounceBuffers {
        allocation: dmabuf_alloc,
        param_pods: dmabuf_pods,
    } = alloc_action
    else {
        panic!("expected AnnounceBuffers");
    };
    assert_eq!(
        dmabuf_alloc,
        BufferAllocationKind::Dmabuf {
            modifier: DRM_FORMAT_MOD_LINEAR
        }
    );
    let (_, Value::Object(dmabuf_buf)) =
        PodDeserializer::deserialize_any_from(&dmabuf_pods[0]).expect("deserialize DMA-BUF params")
    else {
        panic!("expected SPA Object");
    };
    assert_buffer_layout(&dmabuf_buf, 1920 * 4, 4, 3, 1, dmabuf_bit);
}

#[test]
fn hdr10_and_sdr_format_pods_attach_non_mandatory_colorimetry_and_filter_shm() {
    let mut cfg = sample_stream_config();
    cfg.dmabuf_formats = vec![
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_ABGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ];
    cfg.shm_formats = vec![PixelFormat::Xbgr2101010, PixelFormat::Argb8888];

    let pods = build_stream_format_pods(&cfg).expect("build HDR+SDR pods");
    assert_eq!(pods.len(), 4);

    assert_pod_colorimetry(
        &pods[0],
        VideoFormat::BGRx,
        spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );
    assert_pod_colorimetry(
        &pods[1],
        VideoFormat::xBGR_210LE,
        ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
        ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
    );
    assert_pod_colorimetry(
        &pods[2],
        VideoFormat::ABGR_210LE,
        ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
        ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
    );
    assert_pod_colorimetry(
        &pods[3],
        VideoFormat::BGRA,
        spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );
}

fn assert_pod_colorimetry(
    pod_bytes: &[u8],
    expected_fmt: VideoFormat,
    expected_transfer: u32,
    expected_primaries: u32,
) {
    let pod = Pod::from_bytes(pod_bytes).expect("valid pod bytes");
    let mut info = pipewire::spa::param::video::VideoInfoRaw::new();
    info.parse(pod).expect("VideoInfoRaw parses pod");
    assert_eq!(info.format(), expected_fmt);
    assert_eq!(info.color_range(), spa_sys::SPA_VIDEO_COLOR_RANGE_0_255);
    assert_eq!(info.transfer_function(), expected_transfer);
    assert_eq!(info.color_primaries(), expected_primaries);

    let (_, Value::Object(obj)) =
        PodDeserializer::deserialize_any_from(pod.as_bytes()).expect("deserialize pod")
    else {
        panic!("expected SPA Object");
    };
    for (key, expected_id) in [
        (
            FormatProperties::VideoColorRange.as_raw(),
            spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        ),
        (
            FormatProperties::VideoTransferFunction.as_raw(),
            expected_transfer,
        ),
        (
            FormatProperties::VideoColorPrimaries.as_raw(),
            expected_primaries,
        ),
    ] {
        let prop = obj
            .properties
            .iter()
            .find(|p| p.key == key)
            .expect("missing colorimetry property");
        assert_eq!(prop.value, Value::Id(pipewire::spa::utils::Id(expected_id)));
        assert!(!prop.flags.contains(PropertyFlags::MANDATORY));
    }
}

fn parsed_720p_format(
    format: PixelFormat,
    modifiers: Vec<u64>,
    modifier_fixation_required: bool,
) -> ParsedVideoFormat {
    ParsedVideoFormat {
        format,
        width: 1280,
        height: 720,
        framerate_num: 60,
        framerate_denom: 1,
        max_framerate_num: 0,
        max_framerate_denom: 1,
        modifier: modifiers.first().copied(),
        modifiers,
        modifier_fixation_required,
    }
}

#[test]
fn probe_backed_modifier_fixation_caches_planes_and_falls_back_to_memfd() {
    let tiled = 0x0100_0000_0000_0002_u64;
    let mut cfg = sample_stream_config();
    cfg.dmabuf_formats = vec![DmabufFormatOffer {
        fourcc: DRM_FORMAT_XRGB8888,
        modifiers: vec![tiled, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID],
    }];
    let candidates = candidate_modifiers_for_probe(
        &cfg.dmabuf_formats[0].modifiers,
        &[tiled, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID],
    );
    assert_eq!(
        candidates,
        vec![tiled, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
    );

    let parsed = parsed_720p_format(
        PixelFormat::Xrgb8888,
        vec![tiled, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID],
        true,
    );

    let mut ok_backend = MockBackend {
        probe_result: Some(Ok((DRM_FORMAT_MOD_LINEAR, 2))),
        ..MockBackend::default()
    };
    let (action, cached) = resolve_format_negotiation_with_backend(
        &cfg,
        &parsed,
        STREAM_CONNECT_FLAGS,
        4,
        false,
        None,
        &mut ok_backend,
    )
    .expect("probe fixation");
    assert_eq!(
        ok_backend.probe_calls,
        vec![vec![tiled, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]]
    );
    assert!(matches!(
        action,
        FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: Some(DRM_FORMAT_MOD_LINEAR),
            ..
        }
    ));
    assert_eq!(
        cached,
        Some(ProbedModifierCache {
            format: PixelFormat::Xrgb8888,
            width: 1280,
            height: 720,
            modifier: DRM_FORMAT_MOD_LINEAR,
            plane_count: 2,
        })
    );

    let fixated = ParsedVideoFormat {
        modifier: Some(DRM_FORMAT_MOD_LINEAR),
        modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        modifier_fixation_required: false,
        ..parsed.clone()
    };
    let (announced, _) = resolve_format_negotiation_with_backend(
        &cfg,
        &fixated,
        STREAM_CONNECT_FLAGS,
        4,
        true,
        cached,
        &mut ok_backend,
    )
    .expect("reuse cached probe");
    assert_eq!(ok_backend.probe_calls.len(), 1);
    let FormatNegotiationAction::AnnounceBuffers {
        allocation: BufferAllocationKind::Dmabuf { modifier },
        param_pods,
    } = announced
    else {
        panic!("expected AnnounceBuffers");
    };
    assert_eq!(modifier, DRM_FORMAT_MOD_LINEAR);
    let (_, Value::Object(buf_obj)) =
        PodDeserializer::deserialize_any_from(&param_pods[0]).expect("parse ParamBuffers")
    else {
        panic!("expected SPA Object");
    };
    assert_buffer_layout(
        &buf_obj,
        1280 * 4,
        4,
        3,
        2,
        1_i32 << DataType::DmaBuf.as_raw(),
    );
    assert_eq!(param_pods.len(), 5);

    let mut failing_backend = MockBackend {
        probe_result: None,
        ..MockBackend::default()
    };
    let (fallback, cached_none) = resolve_format_negotiation_with_backend(
        &cfg,
        &parsed,
        STREAM_CONNECT_FLAGS,
        4,
        false,
        None,
        &mut failing_backend,
    )
    .expect("probe failure falls back to MemFd");
    assert_eq!(cached_none, None);
    assert!(matches!(
        fallback,
        FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: None,
            ref format_pods,
        } if format_pods.len() == 1
    ));
}

#[test]
fn pipewire_version_parser_handles_1_0_and_1_2_and_malformed_strings() {
    assert_eq!(parse_pipewire_version("1.0.5"), Some((1, 0, 5)));
    assert_eq!(parse_pipewire_version("1.2.0"), Some((1, 2, 0)));
    assert_eq!(parse_pipewire_version("1.2.7"), Some((1, 2, 7)));
    assert_eq!(parse_pipewire_version("1.2.7-rc1"), Some((1, 2, 7)));
    assert_eq!(parse_pipewire_version(" 0.3.85 "), Some((0, 3, 85)));
    assert_eq!(parse_pipewire_version(""), None);
    assert_eq!(parse_pipewire_version("1.2"), None);
    assert_eq!(parse_pipewire_version("1.2.x"), None);
    assert_eq!(parse_pipewire_version("bad"), None);
    assert!(pipewire_library_version().is_some());
}

#[test]
fn slot_table_enforces_single_outstanding_lease_and_tracks_cursor_meta() {
    let mut table = slots::SlotTable::new();
    let mut backend = MockBackend::default();
    let mut ids = Vec::new();
    for i in 0..4_usize {
        let backing = slots::allocate_slot_backing(
            &mut backend,
            64,
            64,
            PixelFormat::Xrgb8888,
            BufferAllocationKind::MemFd,
            u64::try_from(i).unwrap_or(0),
        )
        .expect("allocate memfd backing");
        ids.push(table.insert(1, 0x1000 + i * 8, backing, i == 3));
    }
    assert_eq!(table.len(), 4);
    assert!(table.any_cursor_meta());
    assert_eq!(MAX_OUTSTANDING_LEASES, 1);

    assert_eq!(table.try_mark_leased(0x1000), Some((1, ids[0])));
    assert_eq!(table.leased_count(), 1);
    assert!(!table.can_lease());
    assert_eq!(table.try_mark_leased(0x1008), None);
    assert_eq!(table.mark_returned(1, ids[0]), Some(0x1000));
    assert!(table.can_lease());
    assert_eq!(table.try_mark_leased(0x1008), Some((1, ids[1])));
    assert!(table.remove_by_raw_ptr(0x1008).is_some());
    assert_eq!(table.leased_count(), 0);
    assert_eq!(table.len(), 3);
}

#[test]
fn invalidate_and_empty_helpers_touch_all_planes() {
    let mut chunks = [
        spa_sys::spa_chunk {
            offset: 4,
            size: 100,
            stride: 64,
            flags: 0,
        },
        spa_sys::spa_chunk {
            offset: 8,
            size: 50,
            stride: 32,
            flags: 0,
        },
    ];
    let mut datas = [
        spa_sys::spa_data {
            type_: DataType::DmaBuf.as_raw(),
            flags: spa_sys::SPA_DATA_FLAG_READABLE,
            fd: 10,
            mapoffset: 0,
            maxsize: 104,
            data: ptr::null_mut(),
            chunk: &mut chunks[0],
        },
        spa_sys::spa_data {
            type_: DataType::DmaBuf.as_raw(),
            flags: spa_sys::SPA_DATA_FLAG_READABLE,
            fd: 11,
            mapoffset: 0,
            maxsize: 58,
            data: ptr::null_mut(),
            chunk: &mut chunks[1],
        },
    ];
    let mut spa_buf = spa_sys::spa_buffer {
        n_metas: 0,
        n_datas: 2,
        metas: ptr::null_mut(),
        datas: datas.as_mut_ptr(),
    };
    let mut pw_buf = pipewire::sys::pw_buffer {
        buffer: &mut spa_buf,
        user_data: ptr::null_mut(),
        size: 0,
        requested: 0,
        time: 0,
    };
    let raw = std::ptr::NonNull::from(&mut pw_buf);

    ffi::mark_all_planes_empty(raw);
    for chunk in &chunks {
        assert_eq!(chunk.size, 0);
        assert_eq!(chunk.flags, spa_sys::SPA_CHUNK_FLAG_EMPTY as i32);
    }

    ffi::invalidate_slot_data(raw);
    for data in &datas {
        assert_eq!(data.type_, DataType::Invalid.as_raw());
        assert_eq!(data.fd, -1);
        assert_eq!(data.maxsize, 0);
        assert!(data.data.is_null());
    }
}

#[test]
fn stream_allocator_custom_backend_runs_without_refcell_panic() {
    let cfg = sample_stream_config();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut st = super::SharedStreamState::new(
        cfg,
        tx,
        StreamAllocator::Custom(Box::new(MockBackend::default())),
    );
    assert!(!st.can_lease_slot());
    assert!(st.allocator.ensure_device(Some(0xe280)).is_ok());
}

#[test]
fn refcell_reentrancy_stress_update_cursor_and_destroy() {
    let engine = match super::PwStreamEngine::start() {
        Ok(engine) => engine,
        Err(_) => return,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut cfg = sample_stream_config();
    cfg.dmabuf_device = None;
    cfg.dmabuf_formats.clear();
    if engine
        .send(super::PwCommand::CreateStream {
            config: cfg.clone(),
            event_tx: tx,
        })
        .is_err()
    {
        return;
    }
    for i in 0..10_u32 {
        cfg.width = 640 + i * 16;
        cfg.height = 480 + i * 16;
        let _ = engine.send(super::PwCommand::UpdateParams {
            stream_id: cfg.stream_id,
            config: cfg.clone(),
        });
        let _ = engine.send(super::PwCommand::PushCursorUpdate {
            stream_id: cfg.stream_id,
            cursor: CursorState {
                visible: true,
                x: i32::try_from(i).unwrap_or(0),
                y: 10,
                generation: u64::from(i + 1),
                ..CursorState::default()
            },
        });
        let _ = engine.send(super::PwCommand::SlotReturnedUnused {
            stream_id: cfg.stream_id,
            pool_generation: 1,
            slot_id: 999,
            retry_lease: false,
        });
    }
    let _ = engine.send(super::PwCommand::DestroyStream {
        stream_id: cfg.stream_id,
    });
    engine.shutdown();
    while rx.try_recv().is_ok() {}
}

#[test]
fn planar_yuv_format_pods_colorimetry_ordering_and_odd_dimension_gating() {
    let mut cfg = sample_stream_config();
    cfg.dmabuf_formats = vec![
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_NV12,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_P010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ];
    cfg.shm_formats = vec![PixelFormat::Nv12, PixelFormat::P010, PixelFormat::Xrgb8888];

    let even_pods = build_stream_format_pods(&cfg).expect("even planar pods");
    assert_eq!(even_pods.len(), 5);
    assert_pod_colorimetry_with_range(
        &even_pods[0],
        VideoFormat::NV12,
        spa_sys::SPA_VIDEO_COLOR_RANGE_16_235,
        spa_sys::SPA_VIDEO_TRANSFER_BT709,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );
    assert_pod_colorimetry_with_range(
        &even_pods[1],
        VideoFormat::BGRx,
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );
    assert_pod_colorimetry_with_range(
        &even_pods[2],
        VideoFormat::P010_10LE,
        spa_sys::SPA_VIDEO_COLOR_RANGE_16_235,
        ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
        ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
    );
    assert_pod_colorimetry_with_range(
        &even_pods[3],
        VideoFormat::xBGR_210LE,
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
        ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
    );
    assert_pod_colorimetry_with_range(
        &even_pods[4],
        VideoFormat::BGRx,
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );

    cfg.width = 1921;
    let odd_pods = build_stream_format_pods(&cfg).expect("odd pods omit planar");
    assert_eq!(odd_pods.len(), 3);
    assert_pod_colorimetry_with_range(
        &odd_pods[0],
        VideoFormat::BGRx,
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );
    assert_pod_colorimetry_with_range(
        &odd_pods[1],
        VideoFormat::xBGR_210LE,
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        ffi::SPA_VIDEO_TRANSFER_SMPTE2084,
        ffi::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
    );
    assert_pod_colorimetry_with_range(
        &odd_pods[2],
        VideoFormat::BGRx,
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255,
        spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
    );
}

fn assert_pod_colorimetry_with_range(
    pod_bytes: &[u8],
    expected_fmt: VideoFormat,
    expected_range: u32,
    expected_transfer: u32,
    expected_primaries: u32,
) {
    let pod = Pod::from_bytes(pod_bytes).expect("valid pod bytes");
    let mut info = pipewire::spa::param::video::VideoInfoRaw::new();
    info.parse(pod).expect("VideoInfoRaw parses pod");
    assert_eq!(info.format(), expected_fmt);
    assert_eq!(info.color_range(), expected_range);
    assert_eq!(info.transfer_function(), expected_transfer);
    assert_eq!(info.color_primaries(), expected_primaries);

    let (_, Value::Object(obj)) =
        PodDeserializer::deserialize_any_from(pod.as_bytes()).expect("deserialize pod")
    else {
        panic!("expected SPA Object");
    };
    for (key, expected_id) in [
        (FormatProperties::VideoColorRange.as_raw(), expected_range),
        (
            FormatProperties::VideoTransferFunction.as_raw(),
            expected_transfer,
        ),
        (
            FormatProperties::VideoColorPrimaries.as_raw(),
            expected_primaries,
        ),
    ] {
        let prop = obj
            .properties
            .iter()
            .find(|p| p.key == key)
            .expect("missing colorimetry property");
        assert_eq!(prop.value, Value::Id(pipewire::spa::utils::Id(expected_id)));
        assert!(!prop.flags.contains(PropertyFlags::MANDATORY));
    }
}

#[test]
fn planar_param_buffers_and_negotiation_use_two_planes() {
    let nv12_geom = compute_frame_geometry(1280, 720, PixelFormat::Nv12).expect("NV12 geometry");
    let pod_bytes = build_param_buffers_pod_for_geometry(nv12_geom, true, 4, 2, 3)
        .expect("NV12 ParamBuffers pod");
    let (_, Value::Object(buf_obj)) =
        PodDeserializer::deserialize_any_from(&pod_bytes).expect("parse ParamBuffers")
    else {
        panic!("expected SPA Object");
    };
    assert_buffer_layout(&buf_obj, 1280, 4, 3, 2, 1_i32 << DataType::DmaBuf.as_raw());
    let size_prop = buf_obj
        .properties
        .iter()
        .find(|p| p.key == spa_sys::SPA_PARAM_BUFFERS_size)
        .expect("size property");
    assert_eq!(size_prop.value, Value::Int(1280 * 720 + 1280 * 360));

    let mut cfg = sample_stream_config();
    cfg.dmabuf_formats = vec![DmabufFormatOffer {
        fourcc: DRM_FORMAT_NV12,
        modifiers: vec![DRM_FORMAT_MOD_LINEAR],
    }];
    let even_parsed = parsed_720p_format(PixelFormat::Nv12, vec![DRM_FORMAT_MOD_LINEAR], false);
    let even_action = resolve_format_negotiation(&cfg, &even_parsed, STREAM_CONNECT_FLAGS, 4)
        .expect("resolve even NV12");
    let FormatNegotiationAction::AnnounceBuffers { param_pods, .. } = even_action else {
        panic!("expected AnnounceBuffers for even NV12");
    };
    let (_, Value::Object(even_buf)) =
        PodDeserializer::deserialize_any_from(&param_pods[0]).expect("parse NV12 ParamBuffers")
    else {
        panic!("expected SPA Object");
    };
    assert_buffer_layout(&even_buf, 1280, 4, 3, 2, 1_i32 << DataType::DmaBuf.as_raw());

    let odd_parsed = ParsedVideoFormat {
        width: 1281,
        ..even_parsed
    };
    let odd_action = resolve_format_negotiation(&cfg, &odd_parsed, STREAM_CONNECT_FLAGS, 4)
        .expect("resolve odd NV12 falls back");
    assert!(matches!(
        odd_action,
        FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: None,
            ref format_pods,
        } if format_pods.len() == 1
    ));

    let mut backend = MockBackend::default();
    let (odd_backend_action, odd_probe) = resolve_format_negotiation_with_backend(
        &cfg,
        &odd_parsed,
        STREAM_CONNECT_FLAGS,
        4,
        false,
        None,
        &mut backend,
    )
    .expect("backend odd NV12 falls back");
    assert!(backend.probe_calls.is_empty());
    assert_eq!(odd_probe, None);
    assert!(matches!(
        odd_backend_action,
        FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: None,
            ref format_pods,
        } if format_pods.len() == 1
    ));
}
