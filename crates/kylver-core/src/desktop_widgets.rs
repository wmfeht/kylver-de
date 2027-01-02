// SPDX-License-Identifier: MIT

pub mod animation;
pub mod color;
pub mod mesh;
pub mod mesh_anim;
pub mod mesh_solve;
pub mod placement;

pub use animation::{
    AngleArc, Easing, EvalRequest, Keyframe, LoopDirection, PropertyKey, RetargetConfig,
    RetargetRequest, RetargetedTrack, TrackConflictError, TrackEvalContext, TrackKind, TrackSample,
    TrackWindow, detect_track_conflicts, interpolate_angle_cw_deg,
};
pub use color::{
    Channel, ColorParseError, DitherMode, Opacity, PixelCoord, PremulRgba, Rgba,
    composite_isolated_group, deterministic_dither, linear_to_srgb, parse_hex_color, smoothstep,
    srgb_to_linear,
};
pub use mesh::{
    MAX_MESH_DIM, MAX_MESH_POINTS, MAX_RASTER_DIM, MIN_CELL_JACOBIAN, MIN_MESH_DIM, MeshCell,
    MeshError, MeshGrid, MeshPoint,
};
pub use mesh_anim::{
    MeshTransitionMode, cell_transition_is_safe, classify_mesh_transition,
    find_unsafe_transition_cell, interpolate_mesh_grid, sample_mesh_transition,
};
pub use mesh_solve::{RasterOptions, eval_bilinear, inverse_bilinear};
pub use placement::{
    SNAP_THRESHOLD_PX, SnapAxis, SnapGuide, SnapResult, WidgetAnchor, WidgetHitItem,
    aspect_fit_rect, clamp_widget_rect, compute_widget_origin, letterbox_hit_test,
    pick_topmost_widget, resolve_widget_rect, snap_widget_rect, sort_widgets_back_to_front,
};

#[cfg(test)]
mod tests;
