// SPDX-License-Identifier: MIT

//! Session, power, capture and night light status.

use std::fmt::Write as _;

use kylver_protocol::ipc::{CaptureStatusSnapshot, NightLightSnapshot};
use serde_json::Value;

use super::{fallback_text, non_empty_or};

pub(super) fn format_night_light_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(nl) = data.and_then(|v| serde_json::from_value::<NightLightSnapshot>(v.clone()).ok())
    else {
        return fallback_text(message, data, "Night Light: off");
    };

    let state_label = if !nl.enabled {
        "off"
    } else if nl.active {
        "on (active)"
    } else {
        "on (daytime)"
    };
    let backend_label = if nl.hardware_ctm_active {
        "hardware CTM"
    } else if nl.active {
        "shader CTM"
    } else {
        "idle"
    };

    let mut out = String::new();
    let _ = writeln!(out, "State:       {state_label}");
    let _ = writeln!(out, "Mode:        {}", non_empty_or(&nl.mode, "off"));
    let _ = writeln!(
        out,
        "Temperature: {}K (target: {}K)",
        nl.effective_kelvin, nl.target_night_kelvin
    );
    let _ = writeln!(out, "Backend:     {backend_label}");
    if !nl.yielded_outputs.is_empty() {
        let _ = writeln!(out, "Yielded:     {}", nl.yielded_outputs.join(", "));
    }
    if let Some(ts) = nl.next_transition_unix {
        let _ = writeln!(out, "Next Change: unix {ts}");
    }
    out.trim_end().to_owned()
}

pub(super) fn format_capture_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(status) =
        data.and_then(|v| serde_json::from_value::<CaptureStatusSnapshot>(v.clone()).ok())
    else {
        return fallback_text(message, data, "idle");
    };

    let mut out = String::new();
    if status.recording {
        let secs = status.elapsed_ms / 1000;
        let _ = writeln!(
            out,
            "State:       recording ({:02}:{:02})",
            secs / 60,
            secs % 60
        );
        if let Some([x, y, w, h]) = status.region {
            let _ = writeln!(out, "Region:      {x},{y} {w}x{h}");
        }
        if let Some(ref enc) = status.encoder {
            let _ = writeln!(out, "Encoder:     {enc} ({} FPS)", status.fps);
        }
        let _ = writeln!(out, "Audio:       {}", status.audio.as_str());
        let _ = writeln!(out, "Frames:      {}", status.frames_written);
        if let Some(ref path) = status.output_path {
            let _ = writeln!(out, "Output:      {path}");
        }
    } else {
        let _ = writeln!(out, "State:       idle");
    }
    if let Some(ref shot) = status.last_screenshot_path {
        let _ = writeln!(out, "Last Shot:   {shot}");
    }
    if let Some(ref rec) = status.last_recording_path {
        let _ = writeln!(out, "Last Video:  {rec}");
    }
    out.trim_end().to_owned()
}

pub(super) fn format_lock_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(obj) = data.and_then(Value::as_object) else {
        return fallback_text(message, data, "Session lock status ok");
    };
    let locked = obj.get("locked").and_then(Value::as_bool).unwrap_or(false);
    let phase = obj
        .get("phase")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if locked { "locked" } else { "unlocked" });
    let secure = obj.get("secure").and_then(Value::as_bool);
    let dpms_on = obj.get("dpms_on").and_then(Value::as_bool).unwrap_or(true);

    let mut out = String::new();
    if locked {
        let secure_label = if secure.unwrap_or(false) { "yes" } else { "no" };
        let _ = writeln!(
            out,
            "Locked:     yes (phase: {phase}, secure: {secure_label})"
        );
    } else {
        let _ = writeln!(out, "Locked:     no (phase: {phase})");
    }
    let dpms_label = if dpms_on { "on" } else { "off" };
    let _ = writeln!(out, "DPMS:       {dpms_label}");
    out.trim_end().to_owned()
}

pub(super) fn format_dpms_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(obj) = data.and_then(Value::as_object) else {
        return fallback_text(message, data, "DPMS status ok");
    };
    let dpms_on = obj.get("dpms_on").and_then(Value::as_bool).unwrap_or(true);
    let state_label = if dpms_on { "on" } else { "off" };
    if let Some(output) = obj
        .get("output")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        format!("DPMS:       {state_label} (output: {output})")
    } else {
        format!("DPMS:       {state_label}")
    }
}
