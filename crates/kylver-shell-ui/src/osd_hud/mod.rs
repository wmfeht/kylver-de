// SPDX-License-Identifier: MIT

mod state;
mod surface;
mod sync;
mod view;

#[cfg(test)]
mod tests;

pub use state::{
    EXIT_ANIMATION_MS, NIGHT_LIGHT_MAX_K, NIGHT_LIGHT_MIN_K, OsdAction, OsdEffect, OsdIcon,
    OsdPayload, OsdPhase, OsdState,
};
pub use surface::{OSD_HUD_SLICES, OsdHudSurface};
