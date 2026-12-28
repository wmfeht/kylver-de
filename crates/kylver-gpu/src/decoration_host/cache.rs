// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use rune::render::Instance;
use rune::text::Atlas;

use super::{
    BorderOverlayEffects, BucketedSurface, CachedPatch, DecorationDrawOutput, DecorationSurfaceId,
    GpuError, GradientRingDraw, PlasmaBorderDraw, VulkanHostContext,
};

const BUCKET_STEP_PX: u32 = 128;
const COMPACT_BUCKET_STEP_PX: u32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum WindowSurfaceKey {
    NineSlice { window_id: WindowId, pass_tag: u8 },
    FullFrame { window_id: WindowId, pass_tag: u8 },
    Label { window_id: WindowId },
    TabIndicator { window_id: WindowId },
    OverviewFilterBar,
    OverviewEmptyState,
    OverviewTargetStrip,
    OverviewSectionHeader(u64),
    OverviewCardFrame(u64),
    OverviewGhostCard(u64),
}

impl WindowSurfaceKey {
    pub(super) const fn window_id(self) -> Option<WindowId> {
        match self {
            Self::NineSlice { window_id, .. }
            | Self::FullFrame { window_id, .. }
            | Self::Label { window_id }
            | Self::TabIndicator { window_id } => Some(window_id),
            Self::OverviewFilterBar
            | Self::OverviewEmptyState
            | Self::OverviewTargetStrip
            | Self::OverviewSectionHeader(_)
            | Self::OverviewCardFrame(_)
            | Self::OverviewGhostCard(_) => None,
        }
    }

    pub(super) const fn to_surface_id(self) -> DecorationSurfaceId {
        match self {
            Self::NineSlice {
                window_id,
                pass_tag,
            } => DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            },
            Self::FullFrame {
                window_id,
                pass_tag,
            } => DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            },
            Self::Label { window_id } => DecorationSurfaceId::WindowLabel { window_id },
            Self::TabIndicator { window_id } => DecorationSurfaceId::TabIndicator { window_id },
            Self::OverviewFilterBar => DecorationSurfaceId::OverviewFilterBar,
            Self::OverviewEmptyState => DecorationSurfaceId::OverviewEmptyState,
            Self::OverviewTargetStrip => DecorationSurfaceId::OverviewTargetStrip,
            Self::OverviewSectionHeader(key) => DecorationSurfaceId::OverviewSectionHeader(key),
            Self::OverviewCardFrame(key) => DecorationSurfaceId::OverviewCardFrame(key),
            Self::OverviewGhostCard(key) => DecorationSurfaceId::OverviewGhostCard(key),
        }
    }

    pub(super) fn target_size(self, draw: &Draw<'_>) -> (u32, u32) {
        let step = self.bucket_step();
        (bucket_dim(draw.width, step), bucket_dim(draw.height, step))
    }

    const fn bucket_step(self) -> u32 {
        match self {
            Self::FullFrame { .. } => BUCKET_STEP_PX,
            Self::NineSlice { .. }
            | Self::Label { .. }
            | Self::TabIndicator { .. }
            | Self::OverviewFilterBar
            | Self::OverviewEmptyState
            | Self::OverviewTargetStrip
            | Self::OverviewSectionHeader(_)
            | Self::OverviewCardFrame(_)
            | Self::OverviewGhostCard(_) => COMPACT_BUCKET_STEP_PX,
        }
    }
}

pub(super) enum SurfaceKey {
    Patch(u64),
    Window(WindowSurfaceKey),
}

impl From<DecorationSurfaceId> for SurfaceKey {
    fn from(surface_id: DecorationSurfaceId) -> Self {
        Self::Window(match surface_id {
            DecorationSurfaceId::NineSlicePatch(key) => return Self::Patch(key),
            DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            } => WindowSurfaceKey::NineSlice {
                window_id,
                pass_tag,
            },
            DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            } => WindowSurfaceKey::FullFrame {
                window_id,
                pass_tag,
            },
            DecorationSurfaceId::WindowLabel { window_id } => WindowSurfaceKey::Label { window_id },
            DecorationSurfaceId::TabIndicator { window_id } => {
                WindowSurfaceKey::TabIndicator { window_id }
            }
            DecorationSurfaceId::OverviewFilterBar => WindowSurfaceKey::OverviewFilterBar,
            DecorationSurfaceId::OverviewEmptyState => WindowSurfaceKey::OverviewEmptyState,
            DecorationSurfaceId::OverviewTargetStrip => WindowSurfaceKey::OverviewTargetStrip,
            DecorationSurfaceId::OverviewSectionHeader(hdr_key) => {
                WindowSurfaceKey::OverviewSectionHeader(hdr_key)
            }
            DecorationSurfaceId::OverviewCardFrame(card_key) => {
                WindowSurfaceKey::OverviewCardFrame(card_key)
            }
            DecorationSurfaceId::OverviewGhostCard(ghost_key) => {
                WindowSurfaceKey::OverviewGhostCard(ghost_key)
            }
        })
    }
}

pub(super) struct Draw<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) instances: &'a [Instance],
    pub(super) gradient_effects: &'a [GradientRingDraw],
    pub(super) plasma_effects: &'a [PlasmaBorderDraw],
    pub(super) glyph_atlas: Option<&'a Atlas>,
}

impl<'a> Draw<'a> {
    pub(super) fn text(
        ctx: &'a VulkanHostContext,
        size: (u32, u32),
        instances: &'a [Instance],
        atlas: &'a Atlas,
    ) -> Self {
        Self {
            glyph_atlas: Some(atlas),
            ..Self::shapes(ctx, size, instances, &[])
        }
    }

    pub(super) fn shapes(
        ctx: &'a VulkanHostContext,
        (width, height): (u32, u32),
        instances: &'a [Instance],
        gradient_effects: &'a [GradientRingDraw],
    ) -> Self {
        Self::with_effects(
            ctx,
            (width, height),
            instances,
            BorderOverlayEffects {
                gradients: gradient_effects,
                plasma: &[],
            },
        )
    }

    pub(super) fn with_effects(
        ctx: &'a VulkanHostContext,
        (width, height): (u32, u32),
        instances: &'a [Instance],
        effects: BorderOverlayEffects<'a>,
    ) -> Self {
        Self {
            ctx,
            width,
            height,
            instances,
            gradient_effects: effects.gradients,
            plasma_effects: effects.plasma,
            glyph_atlas: None,
        }
    }

    pub(super) fn patch_metadata(
        &self,
        key: u64,
        target_generation: u64,
        rendered: bool,
    ) -> DecorationDrawOutput {
        DecorationDrawOutput {
            surface_id: DecorationSurfaceId::NineSlicePatch(key),
            target_generation,
            rendered,
            content_width: self.width,
            content_height: self.height,
            target_width: self.width,
            target_height: self.height,
        }
    }

    pub(super) fn validate(&self) -> Result<(), GpuError> {
        let Self {
            ctx, width, height, ..
        } = *self;
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        Ok(())
    }
}

impl CachedPatch {
    pub(super) fn matches(&self, draw: &Draw<'_>) -> bool {
        self.width == draw.width && self.height == draw.height && self.has_rendered
    }
}

impl BucketedSurface {
    pub(super) fn needs_resize(&self, draw: &Draw<'_>, desired: (u32, u32)) -> bool {
        self.target_width < draw.width
            || self.target_height < draw.height
            || self.target_width > desired.0.saturating_mul(2)
            || self.target_height > desired.1.saturating_mul(2)
    }

    pub(super) fn matches(&self, cache_key: u64, draw: &Draw<'_>) -> bool {
        self.last_cache_key == Some(cache_key)
            && self.content_width == draw.width
            && self.content_height == draw.height
            && self.has_rendered
    }

    pub(super) fn metadata(&self, key: WindowSurfaceKey, rendered: bool) -> DecorationDrawOutput {
        DecorationDrawOutput {
            surface_id: key.to_surface_id(),
            target_generation: self.target_generation,
            rendered,
            content_width: self.content_width,
            content_height: self.content_height,
            target_width: self.target_width,
            target_height: self.target_height,
        }
    }
}

const fn bucket_dim(dim: u32, step: u32) -> u32 {
    let d = if dim == 0 { 1 } else { dim };
    d.div_ceil(step) * step
}
