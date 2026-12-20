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
    BUFFER_ALIGN_BYTES, CapturePacing, MAX_DAMAGE_RECTS, PW_ID_INVALID, StreamConfig,
    StreamLifecycle, StreamStateMachine, build_fixated_format_pods, build_param_buffers_pod,
    build_param_meta_pods, build_stream_properties, build_video_format_pods, clamp_damage_rects,
    effective_damage_rects, ffi, parse_video_format_pod,
};
use crate::{
    dmabuf_pool::{
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
        DmabufFormatOffer, PixelFormat,
    },
    wayland_capture::{CursorMode, CursorState, DamageRect},
};

use pipewire::{spa::buffer::DataType, stream::StreamFlags};

use super::{
    FormatNegotiationAction, ParsedVideoFormat, STREAM_CONNECT_FLAGS, build_stream_format_pods,
    resolve_format_negotiation, stream_flags_support_dmabuf,
};
use crate::dmabuf_pool::BufferAllocationKind;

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

    // Pod 0: multi-modifier DMA-BUF pod sets DONT_FIXATE and exposes all modifiers.
    let dmabuf_pod = Pod::from_bytes(&pods[0]).expect("valid DMA-BUF pod bytes");
    let parsed_dmabuf = parse_video_format_pod(dmabuf_pod).expect("parse DMA-BUF format pod");
    assert_video_geometry(&parsed_dmabuf);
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
    let dont_fixate_flag = PropertyFlags::from_bits_retain(spa_sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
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
    let buf_bytes = build_param_buffers_pod(1280, 720, PixelFormat::Argb8888, false, 3)
        .expect("build ParamBuffers");
    let (_, Value::Object(buf_obj)) =
        PodDeserializer::deserialize_any_from(&buf_bytes).expect("parse ParamBuffers")
    else {
        panic!("expected SPA Object for ParamBuffers");
    };
    assert_eq!(buf_obj.type_, SpaTypes::ObjectParamBuffers.as_raw());
    assert_eq!(buf_obj.id, ParamType::Buffers.as_raw());
    assert_buffer_layout(&buf_obj);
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

fn assert_buffer_layout(buf_obj: &Object) {
    assert!(buf_obj.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_align && p.value == Value::Int(BUFFER_ALIGN_BYTES)
    }));
    assert!(buf_obj.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_stride && p.value == Value::Int(1280 * 4)
    }));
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
fn stream_connection_flags_require_explicit_allocation_for_dmabuf() {
    assert_eq!(
        STREAM_CONNECT_FLAGS,
        StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS
    );
    assert!(!stream_flags_support_dmabuf(STREAM_CONNECT_FLAGS));
    assert_explicit_allocation_flags();
}

fn assert_explicit_allocation_flags() {
    assert!(stream_flags_support_dmabuf(
        StreamFlags::DRIVER | StreamFlags::ALLOC_BUFFERS
    ));
    assert!(!stream_flags_support_dmabuf(
        StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS | StreamFlags::ALLOC_BUFFERS
    ));
}

#[test]
fn stream_format_and_buffer_negotiation_match_map_buffers_shm_capabilities() {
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
    assert_no_modifiers(&parsed);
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

    assert_shm_announcement(&cfg, &parsed, expected_shm_mask, dmabuf_bit);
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
    let parsed_fb = parse_video_format_pod(Pod::from_bytes(&format_pods[0]).expect("fallback pod"))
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
    assert_clamped_buffers(&cfg, &fixated_dmabuf, expected_shm_mask);
    assert_explicit_dmabuf(&cfg, &fixated_dmabuf, dmabuf_bit);
}

fn assert_no_modifiers(parsed: &ParsedVideoFormat) {
    assert_eq!(parsed.modifier, None);
    assert!(parsed.modifiers.is_empty());
    assert!(!parsed.modifier_fixation_required);
}

fn assert_shm_announcement(
    cfg: &StreamConfig,
    parsed: &ParsedVideoFormat,
    expected_shm_mask: i32,
    dmabuf_bit: i32,
) {
    // 1. Standard SHM negotiation announces MemFd|MemPtr ParamBuffers and never DmaBuf.
    let action = resolve_format_negotiation(cfg, parsed, STREAM_CONNECT_FLAGS, 3)
        .expect("resolve SHM negotiation");
    let FormatNegotiationAction::AnnounceBuffers {
        allocation,
        param_pods,
    } = action
    else {
        panic!("expected AnnounceBuffers for SHM format");
    };
    assert_eq!(allocation, BufferAllocationKind::MemFd);
    let (_, Value::Object(buf_obj)) =
        PodDeserializer::deserialize_any_from(&param_pods[0]).expect("deserialize ParamBuffers")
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
}

fn assert_clamped_buffers(
    cfg: &StreamConfig,
    fixated_dmabuf: &ParsedVideoFormat,
    expected_shm_mask: i32,
) {
    let clamped_action = resolve_format_negotiation(cfg, fixated_dmabuf, STREAM_CONNECT_FLAGS, 3)
        .expect("resolve defensive MAP_BUFFERS format");
    let FormatNegotiationAction::AnnounceBuffers {
        allocation: clamped_alloc,
        param_pods: clamped_pods,
    } = clamped_action
    else {
        panic!("expected AnnounceBuffers for fixated format");
    };
    assert_eq!(clamped_alloc, BufferAllocationKind::MemFd);
    let (_, Value::Object(clamped_buf)) = PodDeserializer::deserialize_any_from(&clamped_pods[0])
        .expect("deserialize defensive ParamBuffers")
    else {
        panic!("expected SPA Object for ParamBuffers");
    };
    assert!(clamped_buf.properties.iter().any(|p| {
        p.key == spa_sys::SPA_PARAM_BUFFERS_dataType && p.value == Value::Int(expected_shm_mask)
    }));
}

fn assert_explicit_dmabuf(cfg: &StreamConfig, fixated_dmabuf: &ParsedVideoFormat, dmabuf_bit: i32) {
    // 4. Contrast: when explicit ALLOC_BUFFERS (without MAP_BUFFERS) is used, DMA-BUF is
    // allowed and encodes 1 << SPA_DATA_DmaBuf.
    let alloc_action = resolve_format_negotiation(
        cfg,
        fixated_dmabuf,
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

#[test]
fn shm_format_pod_advertises_non_mandatory_bt709_srgb_full_range_colorimetry() {
    let cfg = sample_stream_config();
    let stream_pods = build_stream_format_pods(&cfg).expect("build stream format pods");
    assert_eq!(stream_pods.len(), 1);
    let pod = Pod::from_bytes(&stream_pods[0]).expect("valid SHM pod bytes");

    let mut info = pipewire::spa::param::video::VideoInfoRaw::new();
    info.parse(pod).expect("VideoInfoRaw parses SHM pod");
    assert_eq!(info.color_range(), spa_sys::SPA_VIDEO_COLOR_RANGE_0_255);
    assert_eq!(info.transfer_function(), spa_sys::SPA_VIDEO_TRANSFER_SRGB);
    assert_eq!(
        info.color_primaries(),
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709
    );

    let (_, Value::Object(obj)) =
        PodDeserializer::deserialize_any_from(pod.as_bytes()).expect("deserialize SHM pod")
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
            spa_sys::SPA_VIDEO_TRANSFER_SRGB,
        ),
        (
            FormatProperties::VideoColorPrimaries.as_raw(),
            spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709,
        ),
    ] {
        let prop = obj
            .properties
            .iter()
            .find(|p| p.key == key)
            .unwrap_or_else(|| panic!("missing SPA colorimetry property key {key}"));
        assert_eq!(prop.value, Value::Id(pipewire::spa::utils::Id(expected_id)));
        assert!(
            !prop.flags.contains(PropertyFlags::MANDATORY),
            "colorimetry property {key} must not set SPA_POD_PROP_FLAG_MANDATORY"
        );
    }

    // Verify dual-offer build_video_format_pods() attaches the same hints on the SHM fallback pod.
    let both_pods = build_video_format_pods(&cfg).expect("build both format pods");
    assert_eq!(both_pods.len(), 2);
    let fallback_pod = Pod::from_bytes(&both_pods[1]).expect("valid SHM fallback pod");
    let mut fallback_info = pipewire::spa::param::video::VideoInfoRaw::new();
    fallback_info
        .parse(fallback_pod)
        .expect("VideoInfoRaw parses SHM fallback pod");
    assert_eq!(
        fallback_info.color_range(),
        spa_sys::SPA_VIDEO_COLOR_RANGE_0_255
    );
    assert_eq!(
        fallback_info.transfer_function(),
        spa_sys::SPA_VIDEO_TRANSFER_SRGB
    );
    assert_eq!(
        fallback_info.color_primaries(),
        spa_sys::SPA_VIDEO_COLOR_PRIMARIES_BT709
    );
}
