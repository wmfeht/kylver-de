// SPDX-License-Identifier: MIT

use kylver_core::{
    Action, CompositorState, Effect, LayoutEngine, Rect, Size, WindowId, WindowState,
    reduce_with_layout,
};

use crate::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID, LayoutPluginRegistry,
};

mod drag;
mod floating;
mod focus;
mod overview;
mod snapping;
mod spatial;
mod stacking;

const TILING: [&str; 3] = [
    DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_DWINDLE_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID,
];
const SPLIT: [&str; 2] = [DEFAULT_MASTER_LAYOUT_ID, DEFAULT_DWINDLE_LAYOUT_ID];
const HD: Size = Size::new(1280, 720);
const FULL_HD: Size = Size::new(1920, 1080);

struct Layouts {
    registry: LayoutPluginRegistry,
    available: Vec<String>,
}

impl Layouts {
    fn discover(default: Option<&str>) -> Self {
        let root = super::bundled_root().join("layouts");
        let registry = LayoutPluginRegistry::discover(vec![root], default);
        let available = registry.ordered_layout_ids();
        Self {
            registry,
            available,
        }
    }

    fn desktop(&mut self, layout_id: &str, size: Size) -> Desktop<'_> {
        self.start(
            size,
            Action::SetAvailableLayouts {
                layouts: self.available.clone(),
                default_layout: layout_id.to_owned(),
            },
        )
    }

    fn fresh_workspace(&mut self, layout_id: &str, size: Size) -> Desktop<'_> {
        self.registry.drop_workspace_state(1);
        self.desktop(layout_id, size)
    }

    fn start(&mut self, size: Size, setup: Action) -> Desktop<'_> {
        let mut desktop = Desktop {
            state: CompositorState::new(size),
            registry: &mut self.registry,
        };
        desktop.apply(setup);
        desktop
    }
}

struct Desktop<'a> {
    state: CompositorState,
    registry: &'a mut LayoutPluginRegistry,
}

impl Desktop<'_> {
    fn apply(&mut self, action: Action) -> Vec<Effect> {
        reduce_with_layout(&mut self.state, action, Some(self.registry))
    }

    fn add_windows<const N: usize>(&mut self) -> [WindowId; N] {
        let ids = std::array::from_fn(|_| self.state.allocate_window_id());
        for id in ids {
            self.apply(Action::WindowAdded { id });
        }
        ids
    }

    fn window(&self, id: WindowId) -> &WindowState {
        self.state
            .window(id)
            .unwrap_or_else(|| panic!("missing window {id:?}"))
    }

    fn rect(&self, id: WindowId) -> Rect {
        self.window(id).desired_pose.rect
    }

    fn assert_rects<const N: usize>(&self, expected: [(WindowId, Rect); N], layout_id: &str) {
        for (id, rect) in expected {
            assert_eq!(self.rect(id), rect, "{layout_id}: {id:?}");
        }
    }
}
