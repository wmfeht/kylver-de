// SPDX-License-Identifier: MIT

use kylver_core::hdr::{BT2020_PRIMARIES, D65_WHITE};
use kylver_protocol::ipc::CaptureAudioMode;
use std::{
    path::{Path, PathBuf},
    process::{Child, Stdio},
};
use tracing::warn;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingGpuContext {
    pub render_node_path: Option<PathBuf>,
    pub is_nvidia: bool,
    pub is_software: bool,
    pub allow_nvenc: bool,
}

impl RecordingGpuContext {
    #[must_use]
    pub const fn should_probe_nvenc(&self) -> bool {
        self.is_nvidia || self.allow_nvenc
    }

    #[must_use]
    pub fn vaapi_device_path(&self) -> Option<&Path> {
        if self.is_software {
            return None;
        }
        self.render_node_path.as_deref()
    }
}

#[must_use]
pub fn is_vaapi_encoder(encoder: &str) -> bool {
    matches!(encoder, "h264_vaapi" | "hevc_vaapi" | "av1_vaapi")
}

#[must_use]
pub const fn software_fallback_for_encoder(is_hdr10: bool) -> &'static str {
    if is_hdr10 { "libx265" } else { "libx264" }
}

#[derive(Debug, Clone)]
pub(in crate::capture) struct FfmpegArgsSpec<'a> {
    pub(in crate::capture) width: u32,
    pub(in crate::capture) height: u32,
    pub(in crate::capture) fps: u32,
    pub(in crate::capture) audio: CaptureAudioMode,
    pub(in crate::capture) is_hdr10: bool,
    pub(in crate::capture) encoder: &'a str,
    pub(in crate::capture) vaapi_device: Option<&'a Path>,
    pub(in crate::capture) display_peak_nits: f32,
    pub(in crate::capture) display_min_nits: f32,
    pub(in crate::capture) max_fall_nits: f32,
    pub(in crate::capture) output_path: &'a Path,
}

pub(in crate::capture) fn select_sdr_encoder_from_list(
    encoder_list: &str,
    gpu: &RecordingGpuContext,
    render_node_exists: bool,
    nvidia_exists: bool,
) -> &'static str {
    let can_nvenc = gpu.should_probe_nvenc() && nvidia_exists;
    if can_nvenc && encoder_list.contains("h264_nvenc") {
        return "h264_nvenc";
    }
    let can_vaapi = gpu.vaapi_device_path().is_some() && render_node_exists;
    if can_vaapi && encoder_list.contains("h264_vaapi") {
        return "h264_vaapi";
    }
    "libx264"
}

pub(in crate::capture) fn select_hdr10_encoder_for_gpu(
    encoder_list: &str,
    gpu: &RecordingGpuContext,
    render_node_exists: bool,
    nvidia_exists: bool,
) -> Option<&'static str> {
    let has_nvidia = gpu.should_probe_nvenc() && nvidia_exists;
    let has_vaapi = gpu.vaapi_device_path().is_some() && render_node_exists;
    select_hdr10_encoder_from_list(encoder_list, has_nvidia, has_vaapi)
}

fn query_ffmpeg_encoders(gpu: &RecordingGpuContext) -> Option<(String, bool, bool)> {
    let output = crate::rlimit::command("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .env_remove("WAYLAND_SOCKET")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let render_node_exists = gpu.vaapi_device_path().is_some_and(Path::exists);
    let nvidia_exists = gpu.should_probe_nvenc() && Path::new("/dev/nvidia0").exists();
    Some((text, render_node_exists, nvidia_exists))
}

pub(super) fn probe_ffmpeg_encoder(gpu: &RecordingGpuContext) -> String {
    let Some((text, render_exists, nvidia_exists)) = query_ffmpeg_encoders(gpu) else {
        return "libx264".to_owned();
    };
    select_sdr_encoder_from_list(&text, gpu, render_exists, nvidia_exists).to_owned()
}

pub(super) fn probe_ffmpeg_hdr10_encoder(gpu: &RecordingGpuContext) -> Option<String> {
    let (text, render_exists, nvidia_exists) = query_ffmpeg_encoders(gpu)?;
    select_hdr10_encoder_for_gpu(&text, gpu, render_exists, nvidia_exists).map(str::to_owned)
}

pub(in crate::capture) fn select_hdr10_encoder_from_list(
    encoder_list: &str,
    has_nvidia: bool,
    has_vaapi: bool,
) -> Option<&'static str> {
    let candidates = [
        ("hevc_nvenc", has_nvidia),
        ("hevc_vaapi", has_vaapi),
        ("av1_nvenc", has_nvidia),
        ("av1_vaapi", has_vaapi),
        ("libx265", true),
    ];
    candidates
        .into_iter()
        .find_map(|(name, enabled)| (enabled && encoder_list.contains(name)).then_some(name))
}

fn resolve_default_pulse_monitor() -> Option<String> {
    let out = crate::rlimit::command("pactl")
        .args(["get-default-sink"])
        .env_remove("WAYLAND_SOCKET")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sink = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if sink.is_empty() {
        None
    } else {
        Some(format!("{sink}.monitor"))
    }
}

pub(super) fn spawn_ffmpeg_recorder(
    recording: &super::ActiveRecording,
    gpu: &RecordingGpuContext,
) -> Result<Child, String> {
    let spec = FfmpegArgsSpec {
        width: recording.width,
        height: recording.height,
        fps: recording.fps,
        audio: recording.audio,
        is_hdr10: recording.is_hdr10,
        encoder: &recording.encoder,
        vaapi_device: gpu.vaapi_device_path(),
        display_peak_nits: recording.display_peak_nits,
        display_min_nits: recording.display_min_nits,
        max_fall_nits: recording.max_fall_nits,
        output_path: &recording.output_path,
    };
    let mut cmd = crate::rlimit::command("ffmpeg");
    cmd.env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let monitor = if matches!(
        spec.audio,
        CaptureAudioMode::System | CaptureAudioMode::Both
    ) {
        resolve_default_pulse_monitor()
    } else {
        None
    };
    for arg in build_ffmpeg_args(&spec, monitor.as_deref()) {
        cmd.arg(arg);
    }
    cmd.spawn()
        .map_err(|err| format!("failed to spawn ffmpeg ({}): {err}", spec.encoder))
}

#[must_use]
pub(in crate::capture) fn build_ffmpeg_args(
    spec: &FfmpegArgsSpec<'_>,
    pulse_monitor: Option<&str>,
) -> Vec<String> {
    let input_pix_fmt = if spec.is_hdr10 { "x2bgr10le" } else { "rgba" };
    let mut args: Vec<String> = [
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pixel_format",
        input_pix_fmt,
        "-video_size",
        &format!("{}x{}", spec.width, spec.height),
        "-framerate",
        &spec.fps.to_string(),
        "-i",
        "pipe:0",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    push_audio_inputs(&mut args, spec.audio, pulse_monitor);
    if spec.is_hdr10 {
        push_video_codec_hdr10(&mut args, spec);
    } else {
        push_video_codec_sdr(&mut args, spec.encoder, spec.vaapi_device);
    }
    if spec.audio != CaptureAudioMode::None {
        args.extend(["-c:a", "aac", "-b:a", "192k"].map(str::to_owned));
    }
    args.extend(["-movflags", "+faststart"].map(str::to_owned));
    args.push(spec.output_path.to_string_lossy().into_owned());
    args
}

fn push_audio_inputs(args: &mut Vec<String>, audio: CaptureAudioMode, monitor: Option<&str>) {
    match audio {
        CaptureAudioMode::None => {}
        CaptureAudioMode::System => {
            if let Some(mon) = monitor {
                args.extend(["-f", "pulse", "-i", mon].map(str::to_owned));
            } else {
                warn!(
                    "failed to resolve default Pulse/PipeWire sink monitor; recording video only"
                );
            }
        }
        CaptureAudioMode::Mic => {
            args.extend(["-f", "pulse", "-i", "default"].map(str::to_owned));
        }
        CaptureAudioMode::Both => {
            if let Some(mon) = monitor {
                args.extend(
                    [
                        "-f",
                        "pulse",
                        "-i",
                        mon,
                        "-f",
                        "pulse",
                        "-i",
                        "default",
                        "-filter_complex",
                        "[1:a][2:a]amix=inputs=2:duration=longest:dropout_transition=0[aout]",
                        "-map",
                        "0:v",
                        "-map",
                        "[aout]",
                    ]
                    .map(str::to_owned),
                );
            } else {
                args.extend(["-f", "pulse", "-i", "default"].map(str::to_owned));
            }
        }
    }
}

fn push_vaapi_device(args: &mut Vec<String>, vaapi_device: Option<&Path>) {
    if let Some(path) = vaapi_device {
        args.push("-vaapi_device".to_owned());
        args.push(path.to_string_lossy().into_owned());
    }
}

fn push_vaapi_codec_args(args: &mut Vec<String>, vaapi_device: Option<&Path>, codec_args: &[&str]) {
    push_vaapi_device(args, vaapi_device);
    args.extend(codec_args.iter().copied().map(str::to_owned));
}

fn push_video_codec_sdr(args: &mut Vec<String>, encoder: &str, vaapi_device: Option<&Path>) {
    match encoder {
        "h264_nvenc" => args.extend(
            [
                "-vf",
                "scale=out_color_matrix=bt709:out_range=tv",
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p4",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-cq",
                "20",
                "-pix_fmt",
                "yuv420p",
            ]
            .map(str::to_owned),
        ),
        "h264_vaapi" if vaapi_device.is_some() => push_vaapi_codec_args(
            args,
            vaapi_device,
            &[
                "-vf",
                "scale=out_color_matrix=bt709:out_range=tv,format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-qp",
                "22",
            ],
        ),
        _ => args.extend(
            [
                "-vf",
                "scale=out_color_matrix=bt709:out_range=tv",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "20",
                "-pix_fmt",
                "yuv420p",
            ]
            .map(str::to_owned),
        ),
    }
    args.extend(
        [
            "-color_primaries",
            "bt709",
            "-color_trc",
            "iec61966-2-1",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
        ]
        .map(str::to_owned),
    );
}

fn format_x265_hdr10_params(spec: &FfmpegArgsSpec<'_>) -> String {
    let xy = |v: f32| (f64::from(v) * 50_000.0).round().clamp(0.0, 50_000.0) as u32;
    let peak_cll = spec.display_peak_nits.max(100.0).round() as u32;
    let peak_10k = (f64::from(spec.display_peak_nits.max(100.0)) * 10_000.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32;
    let min_10k = (f64::from(spec.display_min_nits.max(0.0)) * 10_000.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32;
    let fall = spec.max_fall_nits.max(0.0).min(peak_cll as f32).round() as u32;
    // x265 master-display order is G(x,y)B(x,y)R(x,y)WP(x,y)L(max,min).
    format!(
        "hdr-opt=1:repeat-headers=1:master-display=G({},{})B({},{})R({},{})WP({},{})L({},{min_10k}):max-cll={peak_cll},{fall}",
        xy(BT2020_PRIMARIES.green.x),
        xy(BT2020_PRIMARIES.green.y),
        xy(BT2020_PRIMARIES.blue.x),
        xy(BT2020_PRIMARIES.blue.y),
        xy(BT2020_PRIMARIES.red.x),
        xy(BT2020_PRIMARIES.red.y),
        xy(D65_WHITE.x),
        xy(D65_WHITE.y),
        peak_10k,
    )
}

fn push_libx265_args(args: &mut Vec<String>, spec: &FfmpegArgsSpec<'_>) {
    args.extend(
        [
            "-vf",
            "scale=out_color_matrix=bt2020:out_range=tv",
            "-c:v",
            "libx265",
            "-preset",
            "medium",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
        ]
        .map(str::to_owned),
    );
    args.push(format_x265_hdr10_params(spec));
    args.extend(["-tag:v", "hvc1"].map(str::to_owned));
}

const HDR10_HEVC_NVENC_ARGS: &[&str] = &[
    "-vf",
    "scale=out_color_matrix=bt2020:out_range=tv",
    "-c:v",
    "hevc_nvenc",
    "-preset",
    "p4",
    "-tune",
    "hq",
    "-profile:v",
    "main10",
    "-pix_fmt",
    "p010le",
    "-rc",
    "vbr",
    "-cq",
    "20",
    "-tag:v",
    "hvc1",
];

const HDR10_AV1_NVENC_ARGS: &[&str] = &[
    "-vf",
    "scale=out_color_matrix=bt2020:out_range=tv",
    "-c:v",
    "av1_nvenc",
    "-preset",
    "p4",
    "-pix_fmt",
    "p010le",
    "-rc",
    "vbr",
    "-cq",
    "24",
];

const HDR10_HEVC_VAAPI_ARGS: &[&str] = &[
    "-vf",
    "scale=out_color_matrix=bt2020:out_range=tv,format=p010,hwupload",
    "-c:v",
    "hevc_vaapi",
    "-profile:v",
    "main10",
    "-qp",
    "22",
    "-tag:v",
    "hvc1",
];

const HDR10_AV1_VAAPI_ARGS: &[&str] = &[
    "-vf",
    "scale=out_color_matrix=bt2020:out_range=tv,format=p010,hwupload",
    "-c:v",
    "av1_vaapi",
    "-qp",
    "24",
];

fn push_video_codec_hdr10(args: &mut Vec<String>, spec: &FfmpegArgsSpec<'_>) {
    match spec.encoder {
        "hevc_nvenc" => args.extend(HDR10_HEVC_NVENC_ARGS.iter().copied().map(str::to_owned)),
        "av1_nvenc" => args.extend(HDR10_AV1_NVENC_ARGS.iter().copied().map(str::to_owned)),
        "hevc_vaapi" if spec.vaapi_device.is_some() => {
            push_vaapi_codec_args(args, spec.vaapi_device, HDR10_HEVC_VAAPI_ARGS);
        }
        "av1_vaapi" if spec.vaapi_device.is_some() => {
            push_vaapi_codec_args(args, spec.vaapi_device, HDR10_AV1_VAAPI_ARGS);
        }
        _ => push_libx265_args(args, spec),
    }
    args.extend(
        [
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "smpte2084",
            "-colorspace",
            "bt2020nc",
            "-color_range",
            "tv",
        ]
        .map(str::to_owned),
    );
}
