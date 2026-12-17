// SPDX-License-Identifier: MIT

//! Build the ffmpeg command in input, filter, codec and output order.

use kylver_protocol::ipc::CaptureAudioMode;
use std::{
    path::Path,
    process::{Child, Command, Stdio},
};
use tracing::warn;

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
    let super::ActiveRecording {
        width,
        height,
        fps,
        audio,
        ref output_path,
        ref encoder,
        ..
    } = *recording;
    let mut cmd = crate::rlimit::command("ffmpeg");
    cmd.env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgba",
        "-video_size",
        &format!("{width}x{height}"),
        "-framerate",
        &fps.to_string(),
        "-i",
        "pipe:0",
    ]);

    audio_inputs(&mut cmd, audio);
    video_codec(&mut cmd, encoder);
    if audio != CaptureAudioMode::None {
        cmd.args(["-c:a", "aac", "-b:a", "192k"]);
    }

    cmd.args(["-movflags", "+faststart"]);
    cmd.arg(output_path);

    cmd.spawn()
        .map_err(|err| format!("failed to spawn ffmpeg ({encoder}): {err}"))
}

fn audio_inputs(cmd: &mut Command, audio: CaptureAudioMode) {
    match audio {
        CaptureAudioMode::None => {}
        CaptureAudioMode::System => {
            if let Some(monitor) = resolve_default_pulse_monitor() {
                cmd.args(["-f", "pulse", "-i", &monitor]);
            } else {
                warn!(
                    "failed to resolve default Pulse/PipeWire sink monitor; recording video only"
                );
            }
        }
        CaptureAudioMode::Mic => {
            cmd.args(["-f", "pulse", "-i", "default"]);
        }
        CaptureAudioMode::Both => {
            if let Some(monitor) = resolve_default_pulse_monitor() {
                cmd.args([
                    "-f",
                    "pulse",
                    "-i",
                    &monitor,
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
                ]);
            } else {
                cmd.args(["-f", "pulse", "-i", "default"]);
            }
        }
    }
}

fn video_codec(cmd: &mut Command, encoder: &str) {
    match encoder {
        "h264_nvenc" => {
            cmd.args([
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
            ]);
        }
        "h264_vaapi" => {
            cmd.args([
                "-vaapi_device",
                "/dev/dri/renderD128",
                "-vf",
                "format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-qp",
                "22",
            ]);
        }
        _ => {
            cmd.args([
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
            ]);
        }
    }
}
