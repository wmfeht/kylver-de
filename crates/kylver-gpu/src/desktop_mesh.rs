// SPDX-License-Identifier: MIT

mod host;
mod isolation;
mod math;
mod pipeline;
mod retained;
mod shader;

#[cfg(test)]
mod tests;

pub use host::{DesktopMeshHost, DesktopPanelDrawTarget};
#[cfg(test)]
use host::{resolve_clamped_group_geometry, simulate_group_skip_depth};

pub use isolation::{
    GroupCompositePipeline, GroupDrawContext, GroupDrawParams, GroupScissorRect,
    IsolatedGroupTarget, IsolatedGroupTargetPool, MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT,
    composite_group_layers, compute_group_scissor, isolated_target_byte_size,
};
pub use math::{
    MeshCellCoeffs, MeshClipSpec, clip_coverage, encode_srgba8_widget_dither,
    eval_mesh_cell_fragment_linear, smoothstep_unit, solve_cell_uv_cpu,
};
pub use pipeline::DesktopMeshPipeline;
pub use retained::{
    DesktopTrackSampleOutcome, RetainedDesktopPlane, RetainedMeshEntry, union_wire_rect,
};
pub use shader::{
    DESKTOP_MESH_WGSL, MeshCellUniform, MeshDrawSpec, build_cell_uniforms,
    build_validated_mesh_grid,
};
