// SPDX-License-Identifier: MIT

pub mod effect;
pub mod instance;
mod instance_msg;
mod instance_reconcile;
pub mod instance_types;
pub mod sandbox;
mod sandbox_api;
pub mod scene;
pub mod scene_asset;
pub mod scene_paint;
pub mod subscription;
pub mod theme;
pub mod track_state;
pub mod value;

pub use effect::{DesktopEffect, MAX_EFFECTS_PER_TURN, MAX_OUTSTANDING_REQUESTS, parse_effects};
pub use instance::DesktopWidgetInstance;
pub use instance_types::{
    ActiveRequest, CorrelationId, DesktopClock, DesktopContext, FAULT_QUARANTINE_LIMIT,
    FAULT_QUARANTINE_WINDOW_MS, MAX_QUEUE_CAPACITY, OneShotTimer, QueuedEvent,
    ReconciledSubscription, TurnOutcome,
};
pub use sandbox::{
    DESKTOP_INIT_BUDGET, DESKTOP_TURN_BUDGET, DESKTOP_VM_MEMORY_LIMIT_BYTES, DesktopModuleBundle,
    MAX_DESKTOP_SCRIPT_BYTES, MAX_TOTAL_PACKAGE_SCRIPT_BYTES,
};
pub use scene::{
    DesktopNode, DesktopNodeKind, DesktopScene, HitRect, InteractiveKind, MAX_ACTIVE_TRACKS,
    MAX_HIT_RECTS, MAX_MESHES, MAX_PATH_SEGMENTS, MAX_SCENE_NODES, validate_scene,
};
pub use scene_asset::{MAX_ASSET_FILE_BYTES, MAX_DECODED_ASSET_BYTES};
pub use scene_paint::{
    DesktopPaint, EaseKind, GradientStop, KeyframesSpec, LoopSpec, MessageBinding, StrokeCap,
    StrokeJoin, StrokeSpec, TrackKeyframe, TrackLoopDirection, TransformSpec, TweenSpec,
};
pub use subscription::{
    DesktopSubscription, FramePurpose, MAX_FRAME_DT_MS, MAX_FRAME_HZ, MAX_LIVE_TIMERS,
    MAX_TIMER_MS, MIN_AFTER_MS, MIN_EVERY_MS, NORMAL_FRAME_HZ_CAP, PointerEventKind,
    WALL_CLOCK_STEPS_MS, parse_subscriptions,
};
pub use theme::{
    DesktopThemeBorder, DesktopThemeEffects, DesktopThemeMotion, DesktopThemeScale,
    DesktopThemeSnapshot, DesktopThemeSurface, DesktopThemeText, DesktopThemeTransparency,
    DesktopThemeTypography,
};
pub use track_state::{MeshTrack, SceneTrackState};
pub use value::{
    DesktopValue, DesktopValueError, MAX_MESSAGE_BYTES, MAX_MODEL_BYTES, MAX_VALUE_DEPTH,
    decode_luau_value, encode_frozen_luau,
};
