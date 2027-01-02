// SPDX-License-Identifier: MIT

pub mod controls;
pub mod fixture;
pub mod host;
pub mod inspector;
pub mod raster;
pub mod scene_view;

pub use controls::{
    desktop_stage_view, desktop_toolbar_controls, execute_desktop_effect, handle_desktop_command,
    init_desktop_backend, parse_desktop_action, try_parse_desktop_flag, update_desktop_action,
};
pub use fixture::{
    ContextRequest, DEFAULT_DESKTOP_UNIX_S, DesktopFixtureConfig, PermissionOutcome,
    SimulatedService, WallpaperBackdrop,
};
pub use host::{DesktopPreviewHost, DesktopPreviewInit};
pub use inspector::desktop_inspector_panel;
pub use raster::{MeshTileCache, MeshTileRequest, clamp_physical_dim};
pub use scene_view::{SceneRenderOpts, lower_desktop_scene, wallpaper_backdrop_el};
