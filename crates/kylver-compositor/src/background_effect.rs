// SPDX-License-Identifier: MIT

mod region;
mod wayland;

pub use region::{
    MAX_BLUR_REGION_RECTS, MAX_RAW_BLUR_REGION_OPS, coalesce_rects_to_cap, region_attrs_eq,
    resolve_clipped_region_rects,
};
#[cfg(test)]
pub(crate) use wayland::set_test_blur_region;
pub use wayland::{
    BackgroundEffectCachedState, BackgroundEffectState, has_pending_blur_region_dirty,
    mark_pending_explicit_commit, states_blur_rects_and_id, states_have_effective_blur_region,
    surface_blur_rects_and_id, surface_has_effective_blur_region,
};
