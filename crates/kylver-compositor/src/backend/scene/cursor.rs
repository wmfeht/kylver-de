// SPDX-License-Identifier: MIT

//! Software pointer cursor sprite upload, theme generation synchronization, and fallback rasterizer.

use kylver_core::Rect;
use kylver_gpu::{
    GpuError, SceneItem, SceneQuad, SceneQuadFlags, SceneTextureKey, ShmPixelFormat,
    VulkanHostContext,
};
use smithay::{
    input::pointer::CursorIcon,
    utils::{Logical, Point},
};

#[cfg(test)]
use crate::cursor_theme::CursorThemeCache;
use crate::state::KylverState;

use super::{
    StageBSceneHost,
    quads::screen_pose,
    types::{CURSOR_HEIGHT, CURSOR_WIDTH, SOFTWARE_CURSOR_BUFFER_ID},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UploadedSoftwareCursor {
    pub(super) icon: CursorIcon,
    pub(super) scale_120: u32,
    pub(super) logical_width: u32,
    pub(super) logical_height: u32,
    pub(super) logical_hotspot_x: i32,
    pub(super) logical_hotspot_y: i32,
}

pub(super) fn scale_to_scale_120(scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return 120;
    }
    (f64::from(scale) * 120.0).round().clamp(60.0, 480.0) as u32
}

impl StageBSceneHost {
    /// Synchronizes the internal [`crate::cursor_theme::CursorThemeCache`] against
    /// `state.cursor_generation()` and `state.effective_cursor_config()`, clearing any cached
    /// software cursor upload whenever the active theme or logical cursor size changed.
    ///
    /// Returns `true` when the cursor theme or generation changed and any software-cursor frame
    /// should redraw.
    pub fn sync_cursor_generation(&mut self, state: &KylverState) -> bool {
        let state_gen = state.cursor_generation();
        if self.cursor_generation == state_gen {
            return false;
        }
        let was_initialized = self.cursor_generation != u64::MAX;
        let (theme, size) = state.effective_cursor_config();
        let reloaded = self.cursor_theme.reload(theme, size);
        self.cursor_generation = state_gen;
        if reloaded || was_initialized {
            self.uploaded_cursor = None;
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn set_cursor_theme_cache_for_test(&mut self, cache: CursorThemeCache) {
        self.cursor_theme = cache;
        self.cursor_generation = u64::MAX;
        self.uploaded_cursor = None;
    }

    fn cached_cursor_metrics(
        &self,
        icon: CursorIcon,
        scale_120: u32,
    ) -> Option<(u32, u32, i32, i32)> {
        let cached = self.uploaded_cursor?;
        let matches_request = cached.icon == icon && cached.scale_120 == scale_120;
        let has_texture = matches_request && self.shm_cache.contains(SOFTWARE_CURSOR_BUFFER_ID);
        has_texture.then_some((
            cached.logical_width,
            cached.logical_height,
            cached.logical_hotspot_x,
            cached.logical_hotspot_y,
        ))
    }

    pub(super) fn ensure_software_cursor_uploaded(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        icon_and_scale: (CursorIcon, u32),
    ) -> Result<(u32, u32, i32, i32), GpuError> {
        let (icon, scale_120) = icon_and_scale;
        let clamped_scale_120 = scale_120.clamp(60, 480);
        let _ = self.sync_cursor_generation(state);
        if let Some(metrics) = self.cached_cursor_metrics(icon, clamped_scale_120) {
            return Ok(metrics);
        }
        let sprite = self
            .cursor_theme
            .get_for_scale(icon, clamped_scale_120)
            .clone();
        let _ = self.shm_cache.upload_full(
            ctx,
            SOFTWARE_CURSOR_BUFFER_ID,
            sprite.width,
            sprite.height,
            sprite.width * 4,
            ShmPixelFormat::Abgr8888,
            &sprite.rgba8_premul,
        )?;
        let uploaded = UploadedSoftwareCursor {
            icon,
            scale_120: clamped_scale_120,
            logical_width: sprite.logical_width.max(1),
            logical_height: sprite.logical_height.max(1),
            logical_hotspot_x: sprite.logical_hotspot_x,
            logical_hotspot_y: sprite.logical_hotspot_y,
        };
        self.uploaded_cursor = Some(uploaded);
        Ok((
            uploaded.logical_width,
            uploaded.logical_height,
            uploaded.logical_hotspot_x,
            uploaded.logical_hotspot_y,
        ))
    }
}

pub(super) fn push_software_cursor_item(
    items: &mut Vec<SceneItem<'_>>,
    pointer_location: Point<f64, Logical>,
    size: (u32, u32),
    hotspot: (i32, i32),
) {
    let mut quad = SceneQuad::new(screen_pose(
        Rect::new(
            pointer_location.x as f32 - hotspot.0 as f32,
            pointer_location.y as f32 - hotspot.1 as f32,
            size.0.max(1) as f32,
            size.1.max(1) as f32,
        ),
        1.0,
    ));
    quad.flags = SceneQuadFlags {
        force_opaque: false,
        swap_rb: false,
        straight_alpha: false,
        screen_space_uv: false,
    };
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShmBuffer(SOFTWARE_CURSOR_BUFFER_ID),
        quad,
    });
}

/// Returns the default 16×22 RGBA8 pointer arrow pixels (`hotspot = (0, 0)`), shared between the
/// bare-metal DRM software cursor and XWayland's default root cursor.
#[must_use]
pub fn default_cursor_rgba() -> Vec<u8> {
    const PATTERN: [&str; CURSOR_HEIGHT as usize] = [
        "X...............",
        "XX..............",
        "X.X.............",
        "X..X............",
        "X...X...........",
        "X....X..........",
        "X.....X.........",
        "X......X........",
        "X.......X.......",
        "X........X......",
        "X.........X.....",
        "X..........X....",
        "X......XXXXX....",
        "X...X..X........",
        "X..X.X..X.......",
        "X.X..X..X.......",
        "XX....X..X......",
        "X.....X..X......",
        ".......X..X.....",
        ".......X..X.....",
        "........XX......",
        "................",
    ];
    rasterize_cursor_rgba(&PATTERN)
}

fn cursor_pixel_color(
    bytes: &[u8],
    x: usize,
    y: usize,
    span: Option<(usize, usize)>,
) -> Option<[u8; 4]> {
    if bytes[x] == b'X' {
        return Some([11, 14, 20, 255]);
    }
    let (lo, hi) = span?;
    let inside_span = x > lo && x < hi;
    if !inside_span || y >= 20 {
        return None;
    }
    let left_walls = bytes[..x].iter().filter(|&&b| b == b'X').count();
    let is_gap = (13..=17).contains(&y) && left_walls == 2;
    let is_single_stem_row = y == 17 && left_walls == 1;
    (!is_gap && !is_single_stem_row).then_some([244, 247, 252, 255])
}

/// Converts the ASCII outline pattern into RGBA8 bytes with dark outline and bright white interior.
#[must_use]
pub fn rasterize_cursor_rgba(pattern: &[&str]) -> Vec<u8> {
    let mut out = vec![0u8; (CURSOR_WIDTH * CURSOR_HEIGHT * 4) as usize];
    for (y, row) in pattern.iter().enumerate() {
        let bytes = row.as_bytes();
        let span = bytes
            .iter()
            .position(|&b| b == b'X')
            .zip(bytes.iter().rposition(|&b| b == b'X'));
        for x in 0..bytes.len() {
            if let Some(rgba) = cursor_pixel_color(bytes, x, y, span) {
                let idx = (y * (CURSOR_WIDTH as usize) + x) * 4;
                out[idx..idx + 4].copy_from_slice(&rgba);
            }
        }
    }
    out
}
