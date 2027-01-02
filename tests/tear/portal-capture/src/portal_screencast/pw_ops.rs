// SPDX-License-Identifier: MIT

use std::io;

use kylver_portal::{
    dmabuf_pool::{
        BufferAllocationKind, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_XRGB8888,
        DmabufFormatOffer, PixelFormat,
    },
    pw_stream::{
        CapturePacing, FormatNegotiationAction, MAX_DAMAGE_RECTS, PW_ID_INVALID,
        STREAM_CONNECT_FLAGS, StreamConfig, StreamLifecycle, StreamStateMachine,
        build_fixated_format_pods, build_param_buffers_pod, build_param_meta_pods,
        build_video_format_pods, candidate_modifiers_for_probe, clamp_damage_rects,
        effective_damage_rects, parse_pipewire_version, parse_video_format_pod,
        resolve_format_negotiation,
    },
    wayland_capture::{CursorMode, DamageRect},
};
use pipewire::{
    spa::{
        param::{ParamType, format::FormatProperties},
        pod::{Object, Pod, Property, Value, serialize::PodSerializer},
        utils::SpaTypes,
    },
    stream::{StreamFlags, StreamState},
};

use super::actions::FormatCase;

pub struct PwOps {
    stream_sm: StreamStateMachine,
}

impl PwOps {
    pub fn new() -> Self {
        Self {
            stream_sm: StreamStateMachine::new(),
        }
    }

    pub fn negotiate_pw_format(&self, case: FormatCase) -> Result<(), (String, String)> {
        match case {
            FormatCase::ValidXrgbLinear => check_valid_xrgb_linear(),
            FormatCase::ValidMultiModifierDontFixate => check_multi_modifier_fixation(),
            FormatCase::OddDimNv12Fallback => check_odd_dim_nv12_fallback(),
            FormatCase::ShmOnlyFallback => check_shm_only_fallback(),
            FormatCase::CorruptPodBytes => check_corrupt_pod(),
            FormatCase::WrongObjectTypePod => check_wrong_object_type_pod(),
        }
    }

    pub fn stream_state_step(&mut self, step: u8) -> Result<(), (String, String)> {
        let was_destroyed = matches!(self.stream_sm.state(), StreamLifecycle::Destroyed);
        let prev_node_id = self.stream_sm.node_id();
        let transition = self.apply_stream_step(step);
        if was_destroyed {
            let changed = !matches!(transition.state, StreamLifecycle::Destroyed)
                || transition.assigned_node_id.is_some()
                || transition.pacing_change.is_some();
            if changed {
                return Err((
                    "destroyed-stream-transitioned".to_owned(),
                    format!("Destroyed stream transitioned: {transition:?}"),
                ));
            }
            return Ok(());
        }
        if prev_node_id.is_some() && transition.assigned_node_id.is_some() {
            return Err((
                "duplicate-node-id-assignment".to_owned(),
                "StreamStateMachine assigned node_id more than once".to_owned(),
            ));
        }
        self.verify_pacing()?;
        if matches!(self.stream_sm.state(), StreamLifecycle::Destroyed) {
            self.stream_sm = StreamStateMachine::new();
        }
        Ok(())
    }

    fn apply_stream_step(&mut self, step: u8) -> kylver_portal::pw_stream::LifecycleTransition {
        match step % 6 {
            0 => self
                .stream_sm
                .on_pw_state_changed(&StreamState::Connecting, PW_ID_INVALID),
            1 => self.stream_sm.on_pw_state_changed(&StreamState::Paused, 42),
            2 => self
                .stream_sm
                .on_pw_state_changed(&StreamState::Streaming, 42),
            3 => self
                .stream_sm
                .on_pw_state_changed(&StreamState::Unconnected, PW_ID_INVALID),
            4 => self
                .stream_sm
                .on_pw_state_changed(&StreamState::Error("sink closed".to_owned()), PW_ID_INVALID),
            _ => self.stream_sm.mark_destroyed(),
        }
    }

    fn verify_pacing(&self) -> Result<(), (String, String)> {
        let streaming = matches!(self.stream_sm.state(), StreamLifecycle::Streaming { .. });
        let expected = if streaming {
            CapturePacing::Active
        } else {
            CapturePacing::Paused
        };
        if self.stream_sm.pacing() != expected {
            return Err((
                "stream-pacing-mismatch".to_owned(),
                format!(
                    "state={:?} but pacing={:?}",
                    self.stream_sm.state(),
                    self.stream_sm.pacing()
                ),
            ));
        }
        Ok(())
    }
}

fn make_stream_config(size: (u32, u32), offers: Vec<DmabufFormatOffer>) -> StreamConfig {
    StreamConfig {
        stream_id: 1,
        session_label: "tear".to_owned(),
        stream_index: 0,
        target_label: "DP-1".to_owned(),
        width: size.0,
        height: size.1,
        max_refresh_hz: 60,
        cursor_mode: CursorMode::Metadata,
        dmabuf_device: Some(0xe280),
        dmabuf_formats: offers,
        shm_formats: vec![PixelFormat::Xrgb8888, PixelFormat::Argb8888],
    }
}

fn parse_pod_bytes(
    bytes: &[u8],
) -> Result<kylver_portal::pw_stream::ParsedVideoFormat, (String, String)> {
    let pod = Pod::from_bytes(bytes)
        .ok_or_else(|| ("pod-align".to_owned(), "unaligned pod".to_owned()))?;
    parse_video_format_pod(pod).map_err(|e| ("parse-pod".to_owned(), e.to_string()))
}

fn check_valid_xrgb_linear() -> Result<(), (String, String)> {
    let cfg = make_stream_config(
        (640, 480),
        vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }],
    );
    let pods =
        build_video_format_pods(&cfg).map_err(|e| ("build-pods".to_owned(), e.to_string()))?;
    let parsed = parse_pod_bytes(&pods[0])?;
    if parsed.modifier_fixation_required || parsed.modifier != Some(DRM_FORMAT_MOD_LINEAR) {
        return Err((
            "xrgb-linear-parse".to_owned(),
            format!("unexpected parsed offer: {parsed:?}"),
        ));
    }
    let action = resolve_format_negotiation(&cfg, &parsed, STREAM_CONNECT_FLAGS, 4)
        .map_err(|e| ("resolve-neg".to_owned(), e.to_string()))?;
    let expected = matches!(
        action,
        FormatNegotiationAction::AnnounceBuffers {
            allocation: BufferAllocationKind::Dmabuf {
                modifier: DRM_FORMAT_MOD_LINEAR
            },
            ..
        }
    );
    if !expected {
        return Err((
            "xrgb-linear-announce".to_owned(),
            format!("expected Dmabuf LINEAR AnnounceBuffers, got {action:?}"),
        ));
    }
    let _ = build_param_buffers_pod(640, 480, PixelFormat::Xrgb8888, true, 4)
        .map_err(|e| ("param-buffers".to_owned(), e.to_string()))?;
    let _ = build_param_meta_pods(CursorMode::Metadata)
        .map_err(|e| ("param-meta".to_owned(), e.to_string()))?;
    Ok(())
}

fn check_multi_modifier_fixation() -> Result<(), (String, String)> {
    let tiled = 0x0300_0000_0060_6014_u64;
    let cfg = make_stream_config(
        (1920, 1080),
        vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![tiled, DRM_FORMAT_MOD_LINEAR],
        }],
    );
    let pods =
        build_video_format_pods(&cfg).map_err(|e| ("build-pods".to_owned(), e.to_string()))?;
    let parsed = parse_pod_bytes(&pods[0])?;
    if !parsed.modifier_fixation_required || parsed.modifiers.len() != 2 {
        return Err((
            "multi-mod-dont-fixate".to_owned(),
            format!("expected fixation_required with 2 modifiers, got {parsed:?}"),
        ));
    }
    let action = resolve_format_negotiation(&cfg, &parsed, STREAM_CONNECT_FLAGS, 4)
        .map_err(|e| ("resolve-fixate".to_owned(), e.to_string()))?;
    let FormatNegotiationAction::UpdateEnumFormat {
        chosen_modifier: Some(chosen),
        format_pods,
    } = action
    else {
        return Err((
            "multi-mod-must-fixate".to_owned(),
            format!("expected UpdateEnumFormat with chosen modifier, got {action:?}"),
        ));
    };
    verify_fixated_pod(&cfg, &parsed, chosen, !format_pods.is_empty())?;
    let probe =
        candidate_modifiers_for_probe(&[tiled, DRM_FORMAT_MOD_LINEAR], &[DRM_FORMAT_MOD_LINEAR]);
    if probe != vec![DRM_FORMAT_MOD_LINEAR] {
        return Err((
            "candidate-modifiers-probe".to_owned(),
            format!("unexpected probe candidates: {probe:?}"),
        ));
    }
    Ok(())
}

fn verify_fixated_pod(
    cfg: &StreamConfig,
    parsed: &kylver_portal::pw_stream::ParsedVideoFormat,
    chosen: u64,
    has_format_pods: bool,
) -> Result<(), (String, String)> {
    let (fixated_mod, fixated_pods) = build_fixated_format_pods(cfg, parsed)
        .map_err(|e| ("build-fixated".to_owned(), e.to_string()))?;
    let reparsed = parse_pod_bytes(&fixated_pods[0])?;
    let valid = !reparsed.modifier_fixation_required
        && reparsed.modifier == Some(chosen)
        && fixated_mod == Some(chosen)
        && has_format_pods;
    if !valid {
        return Err((
            "fixated-pod-invalid".to_owned(),
            format!("fixated pod must have single modifier {chosen}: {reparsed:?}"),
        ));
    }
    Ok(())
}

fn check_odd_dim_nv12_fallback() -> Result<(), (String, String)> {
    let cfg = make_stream_config(
        (321, 241),
        vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_NV12,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }],
    );
    let pods =
        build_video_format_pods(&cfg).map_err(|e| ("build-pods".to_owned(), e.to_string()))?;
    let parsed = parse_pod_bytes(&pods[0])?;
    if parsed.format == PixelFormat::Nv12 || parsed.modifier.is_some() {
        return Err((
            "odd-nv12-not-filtered".to_owned(),
            format!("odd-dimension NV12 was not filtered to SHM fallback: {parsed:?}"),
        ));
    }
    let mut odd_nv12 = parsed;
    odd_nv12.format = PixelFormat::Nv12;
    odd_nv12.modifier = Some(DRM_FORMAT_MOD_LINEAR);
    let action = resolve_format_negotiation(&cfg, &odd_nv12, STREAM_CONNECT_FLAGS, 4)
        .map_err(|e| ("resolve-odd-nv12".to_owned(), e.to_string()))?;
    if !matches!(
        action,
        FormatNegotiationAction::UpdateEnumFormat {
            chosen_modifier: None,
            ..
        }
    ) {
        return Err((
            "odd-nv12-must-fallback-shm".to_owned(),
            format!("expected SHM UpdateEnumFormat fallback, got {action:?}"),
        ));
    }
    Ok(())
}

fn check_shm_only_fallback() -> Result<(), (String, String)> {
    let cfg = make_stream_config(
        (320, 240),
        vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }],
    );
    let pods =
        build_video_format_pods(&cfg).map_err(|e| ("build-pods".to_owned(), e.to_string()))?;
    let parsed = parse_pod_bytes(&pods[0])?;
    let flags = StreamFlags::ALLOC_BUFFERS | StreamFlags::MAP_BUFFERS;
    let action = resolve_format_negotiation(&cfg, &parsed, flags, 4)
        .map_err(|e| ("resolve-shm".to_owned(), e.to_string()))?;
    if !matches!(
        action,
        FormatNegotiationAction::AnnounceBuffers {
            allocation: BufferAllocationKind::MemFd,
            ..
        }
    ) {
        return Err((
            "map-buffers-must-use-memfd".to_owned(),
            format!("expected MemFd when MAP_BUFFERS is set, got {action:?}"),
        ));
    }
    check_damage_and_version_helpers()
}

fn check_damage_and_version_helpers() -> Result<(), (String, String)> {
    let many: Vec<DamageRect> = (0..32)
        .map(|i| DamageRect {
            x: i * 10 - 20,
            y: i * 5 - 10,
            width: 40,
            height: 30,
        })
        .collect();
    let clamped = clamp_damage_rects(&many, 320, 240);
    if clamped.len() > MAX_DAMAGE_RECTS {
        return Err((
            "damage-rects-exceed-max".to_owned(),
            format!("clamped {} rects > MAX_DAMAGE_RECTS", clamped.len()),
        ));
    }
    let eff = effective_damage_rects(&[], 320, 240);
    let full_ok = eff.len() == 1 && eff[0].width == 320 && eff[0].height == 240;
    if !full_ok {
        return Err((
            "effective-damage-empty".to_owned(),
            format!("unexpected empty effective damage: {eff:?}"),
        ));
    }
    if parse_pipewire_version("1.4.2") != Some((1, 4, 2)) || parse_pipewire_version("bad").is_some()
    {
        return Err((
            "pw-version-parse".to_owned(),
            "parse_pipewire_version returned unexpected result".to_owned(),
        ));
    }
    Ok(())
}

fn check_corrupt_pod() -> Result<(), (String, String)> {
    let garbage: [u64; 2] = [0xdead_beef_cafe_babe, 0x0123_4567_89ab_cdef];
    let bytes: Vec<u8> = garbage.iter().flat_map(|v| v.to_ne_bytes()).collect();
    if let Some(pod) = Pod::from_bytes(&bytes)
        && parse_video_format_pod(pod).is_ok()
    {
        return Err((
            "corrupt-pod-parsed".to_owned(),
            "parse_video_format_pod succeeded on garbage bytes".to_owned(),
        ));
    }
    Ok(())
}

fn check_wrong_object_type_pod() -> Result<(), (String, String)> {
    let obj = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![Property::new(
            FormatProperties::MediaType.as_raw(),
            Value::Int(1),
        )],
    };
    let mut cursor = io::Cursor::new(Vec::new());
    PodSerializer::serialize(&mut cursor, &Value::Object(obj))
        .map_err(|e| ("serialize-pod".to_owned(), e.to_string()))?;
    let bytes = cursor.into_inner();
    if parse_pod_bytes(&bytes).is_ok() {
        return Err((
            "wrong-type-pod-parsed".to_owned(),
            "parse_video_format_pod accepted ObjectParamBuffers pod".to_owned(),
        ));
    }
    Ok(())
}
