// SPDX-License-Identifier: MIT

pub mod editor;
mod editor_inspector;
mod editor_modals;
pub mod editor_types;
pub mod scene_lower;
pub mod scene_lower_mesh;
pub mod theme_util;

#[cfg(test)]
mod tests;

pub use editor::render_desktop_editor_overlay;
pub use editor_types::{
    AuditSummaryRow, DesktopEditorOverlayModel, PermissionApprovalModalState, PermissionRulePrompt,
    PlacementInspectorModel, PluginSettingField, WidgetChooserItem,
};
pub use scene_lower::{
    AccessibleWidgetAction, LowerSceneInput, LoweredDesktopScene, LoweredHitRecord,
    LoweredTextItem, LoweringPath, lower_desktop_scene,
};
pub use scene_lower_mesh::{
    CachedMeshTile, CpuMeshTileCache, MAX_CACHED_MESH_TILES, MeshWireRequest, TileRasterRequest,
    mesh_paint_to_wire,
};
pub use theme_util::{
    DesktopChromePalette, EDITOR_ACTION_HEIGHT_PX, EDITOR_HANDLE_SIZE_PX, MIN_HIT_TARGET_PX,
    MIN_NON_TEXT_CONTRAST_RATIO, MIN_TEXT_CONTRAST_RATIO, ensure_contrast, ensure_contrast_on_all,
    opaque, parse_hex_rgba_or, rgba_to_rune_color,
};
