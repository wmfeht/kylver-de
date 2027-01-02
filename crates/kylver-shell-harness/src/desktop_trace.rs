// SPDX-License-Identifier: MIT

mod replay;
mod sanitize;
mod types;

pub use replay::{
    build_trace_context, build_trace_theme, diff_model_keys, format_utc_clock,
    next_timer_deadline_ms, next_wall_clock_due_ms, replay_desktop_trace,
    replay_desktop_trace_with_permissions, scene_text_map, snapshot_tracks,
    snapshot_tracks_with_prev,
};
pub use sanitize::{
    contains_sensitive_string, export_sanitized_trace, sanitize_trace_json,
    validate_sanitized_trace_json,
};
pub use types::{
    DesktopTrace, TRACE_FORMAT_VERSION, TraceEvent, TraceReplayReport, TraceStepRecord,
    TraceThemeConfig, TraceTrackSnapshot, TrackStopReason,
};
