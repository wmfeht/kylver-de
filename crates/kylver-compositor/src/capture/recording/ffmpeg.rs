// SPDX-License-Identifier: MIT

//! Build the ffmpeg command in input, filter, codec and output order for SDR BT.709 and verbatim
//! 4-bpp `x2bgr10le` HDR10 BT.2020 recordings.

use kylver_core::hdr::{BT2020_PRIMARIES, D65_WHITE};
use kylver_protocol::ipc::CaptureAudioMode;
use std::{
    path::Path,
    process::{Child, Stdio},
};
use tracing::warn;

/// Pure recording parameters used to build `ffmpeg` CLI arguments (also testable directly).
#[derive(Debug, Clone)]
pub(in crate::capture) struct FfmpegArgsSpec<'a> {
    pub(in crate::capture) width: u32,
    pub(in crate::capture) height: u32,
    pub(in crate::capture) fps: u32,
    pub(in crate::capture) audio: CaptureAudioMode,
    pub(in crate::capture) is_hdr10: bool,
    pub(in crate::capture) encoder: &'a str,
    pub(in crate::capture) display_peak_nits: f32,
    pub(in crate::capture) display_min_nits: f32,
    pub(in crate::capture) max_fall_nits: f32,
    pub(in crate::capture) output_path: &'a Path,
}

pub(super) fn probe_ffmpeg_encoder() -> String {
    let output = crate::rlimit::command("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .env_remove("WAYLAND_SOCKET")
        .output();
    let Ok(out) = output else {
        return "libx264".to_owned();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    // Prefer NVIDIA NVENC when a GPU device node exists, then VAAPI, then libx264.
    if text.contains("h264_nvenc") && Path::new("/dev/nvidia0").exists() {
        return "h264_nvenc".to_owned();
    }
    if text.contains("h264_vaapi") && Path::new("/dev/dri/renderD128").exists() {
        return "h264_vaapi".to_owned();
    }
    "libx264".to_owned()
}

/// Selects the best available 10-bit HDR10 encoder (`hevc_nvenc`, `hevc_vaapi`, `av1_nvenc`,
/// `av1_vaapi`, `libx265`), returning `None` when none are installed or probing fails.
pub(super) fn probe_ffmpeg_hdr10_encoder() -> Option<String> {
    let output = crate::rlimit::command("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .env_remove("WAYLAND_SOCKET")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    select_hdr10_encoder_from_list(
        &text,
        Path::new("/dev/nvidia0").exists(),
        Path::new("/dev/dri/renderD128").exists(),
    )
    .map(str::to_owned)
}

pub(in crate::capture) fn select_hdr10_encoder_from_list(
    encoder_list: &str,
    has_nvidia: bool,
    has_vaapi: bool,
) -> Option<&'static str> {
    if has_nvidia && encoder_list.contains("hevc_nvenc") {
        return Some("hevc_nvenc");
    }
    if has_vaapi && encoder_list.contains("hevc_vaapi") {
        return Some("hevc_vaapi");
    }
    if has_nvidia && encoder_list.contains("av1_nvenc") {
        return Some("av1_nvenc");
    }
    if has_vaapi && encoder_list.contains("av1_vaapi") {
        return Some("av1_vaapi");
    }
    if encoder_list.contains("libx265") {
        return Some("libx265");
    }
    None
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

pub(super) fn spawn_ffmpeg_recorder(recording: &super::ActiveRecording) -> Result<Child, String> {
    let spec = FfmpegArgsSpec {
        width: recording.width,
        height: recording.height,
        fps: recording.fps,
        audio: recording.audio,
        is_hdr10: recording.is_hdr10,
        encoder: &recording.encoder,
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

/// Builds the exact `ffmpeg` argument vector for SDR BT.709 or HDR10 `x2bgr10le` BT.2020.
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
        push_video_codec_sdr(&mut args, spec.encoder);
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

fn push_video_codec_sdr(args: &mut Vec<String>, encoder: &str) {
    match encoder {
        "h264_nvenc" => {
            args.extend(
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
            );
        }
        "h264_vaapi" => {
            args.extend(
                [
                    "-vaapi_device",
                    "/dev/dri/renderD128",
                    "-vf",
                    "scale=out_color_matrix=bt709:out_range=tv,format=nv12,hwupload",
                    "-c:v",
                    "h264_vaapi",
                    "-qp",
                    "22",
                ]
                .map(str::to_owned),
            );
        }
        _ => {
            args.extend(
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
            );
        }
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

fn push_video_codec_hdr10(args: &mut Vec<String>, spec: &FfmpegArgsSpec<'_>) {
    match spec.encoder {
        "hevc_nvenc" => {
            args.extend(
                [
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
                ]
                .map(str::to_owned),
            );
        }
        "hevc_vaapi" => {
            args.extend(
                [
                    "-vaapi_device",
                    "/dev/dri/renderD128",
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
                ]
                .map(str::to_owned),
            );
        }
        "av1_nvenc" => {
            args.extend(
                [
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
                ]
                .map(str::to_owned),
            );
        }
        "av1_vaapi" => {
            args.extend(
                [
                    "-vaapi_device",
                    "/dev/dri/renderD128",
                    "-vf",
                    "scale=out_color_matrix=bt2020:out_range=tv,format=p010,hwupload",
                    "-c:v",
                    "av1_vaapi",
                    "-qp",
                    "24",
                ]
                .map(str::to_owned),
            );
        }
        _ => {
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
