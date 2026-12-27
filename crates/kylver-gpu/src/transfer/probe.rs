// SPDX-License-Identifier: MIT

use kylver_tokens::SecondaryCopyMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZeroCopyVariant {
    DisplayAllocated,
    RenderAllocated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrossGpuPresentationTier {
    ZeroCopy(ZeroCopyVariant),
    GpuBlit,
    CpuFallback,
}

impl CrossGpuPresentationTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZeroCopy(_) => "zero-copy",
            Self::GpuBlit => "gpu-blit",
            Self::CpuFallback => "cpu-fallback",
        }
    }

    #[must_use]
    pub const fn is_cpu_fallback(self) -> bool {
        matches!(self, Self::CpuFallback)
    }

    #[must_use]
    pub const fn is_gpu_blit(self) -> bool {
        matches!(self, Self::GpuBlit)
    }

    #[must_use]
    pub const fn is_zero_copy(self) -> bool {
        matches!(self, Self::ZeroCopy(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CrossGpuProbeCaps {
    pub render_supports_dmabuf_export: bool,
    pub display_is_dumb_only: bool,
    pub zero_copy_display_allocated: bool,
    pub zero_copy_render_allocated: bool,
    pub gpu_blit_supported: bool,
}

const fn can_use_gpu_transfer(mode: SecondaryCopyMode, caps: &CrossGpuProbeCaps) -> bool {
    if matches!(mode, SecondaryCopyMode::Cpu) {
        return false;
    }
    caps.render_supports_dmabuf_export && !caps.display_is_dumb_only
}

const fn choose_zero_copy_variant(caps: &CrossGpuProbeCaps) -> Option<ZeroCopyVariant> {
    if caps.zero_copy_display_allocated {
        Some(ZeroCopyVariant::DisplayAllocated)
    } else if caps.zero_copy_render_allocated {
        Some(ZeroCopyVariant::RenderAllocated)
    } else {
        None
    }
}

#[must_use]
pub const fn choose_cross_gpu_tier(
    mode: SecondaryCopyMode,
    caps: &CrossGpuProbeCaps,
) -> CrossGpuPresentationTier {
    if !can_use_gpu_transfer(mode, caps) {
        return CrossGpuPresentationTier::CpuFallback;
    }
    if matches!(mode, SecondaryCopyMode::Auto | SecondaryCopyMode::ZeroCopy)
        && let Some(variant) = choose_zero_copy_variant(caps)
    {
        return CrossGpuPresentationTier::ZeroCopy(variant);
    }
    if matches!(mode, SecondaryCopyMode::Auto | SecondaryCopyMode::GpuBlit)
        && caps.gpu_blit_supported
    {
        return CrossGpuPresentationTier::GpuBlit;
    }
    CrossGpuPresentationTier::CpuFallback
}
