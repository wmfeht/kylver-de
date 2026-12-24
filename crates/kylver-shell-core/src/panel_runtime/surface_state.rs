// SPDX-License-Identifier: MIT

//! Panel registration, visibility transitions, and viewport validation.

use kylver_services::ServiceSlice;

use super::observation::PanelObservation;
use super::{CpuPanelRuntime, SurfaceSpec};

pub(super) struct PanelSurface {
    pub spec: SurfaceSpec,
    pub visible: bool,
    pub observation: PanelObservation,
    pub interested_slices: &'static [ServiceSlice],
}

impl PanelSurface {
    pub(super) fn new(spec: SurfaceSpec, interested_slices: &'static [ServiceSlice]) -> Self {
        Self {
            visible: spec.initially_visible,
            observation: PanelObservation::default(),
            spec,
            interested_slices,
        }
    }

    pub(super) fn change_visibility(&mut self, visible: bool) -> bool {
        if self.visible == visible {
            return false;
        }
        self.observation.clear();
        self.visible = visible;
        true
    }
}

#[derive(Clone, Copy)]
pub(super) struct Viewport {
    pub logical_size: (f32, f32),
    pub scale: f32,
}

impl Viewport {
    pub(super) const INITIAL: Self = Self {
        logical_size: (1.0, 1.0),
        scale: 1.0,
    };

    /// Keep the last valid value independently for each invalid dimension or scale.
    pub(super) fn updated(self, logical_size: (f32, f32), scale: f32) -> Self {
        let width = if logical_size.0.is_finite() && logical_size.0 >= 1.0 {
            logical_size.0
        } else {
            self.logical_size.0
        };
        let height = if logical_size.1.is_finite() && logical_size.1 >= 1.0 {
            logical_size.1
        } else {
            self.logical_size.1
        };
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            self.scale
        };
        Self {
            logical_size: (width, height),
            scale,
        }
    }

    fn matches(self, other: Self) -> bool {
        (self.logical_size.0 - other.logical_size.0).abs() < 0.01
            && (self.logical_size.1 - other.logical_size.1).abs() < 0.01
            && (self.scale - other.scale).abs() < 0.001
    }
}

impl<S: 'static> CpuPanelRuntime<S> {
    /// Updates logical viewport size and scale, marking the panel dirty when changed.
    pub fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        let next = self.viewport.updated(logical_size, scale);
        if self.viewport.matches(next) {
            return;
        }
        self.viewport = next;
        self.runtime.set_viewport(next.logical_size, next.scale);
        self.dirty = true;
    }
}
