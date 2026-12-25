// SPDX-License-Identifier: MIT

use std::cell::RefCell;

use smithay::{
    reexports::wayland_server::{
        Resource,
        backend::ObjectId,
        protocol::{wl_output::Transform, wl_surface::WlSurface},
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::{
            BufferAssignment, RectangleKind, RegionAttributes, SubsurfaceCachedState,
            SurfaceAttributes, SurfaceData, TraversalAction, get_parent, with_states,
            with_surface_tree_upward,
        },
        viewporter::ViewportCachedState,
    },
};

type Location = Point<i32, Logical>;

fn mapped(states: &SurfaceData) -> bool {
    matches!(
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer,
        Some(BufferAssignment::NewBuffer(_))
    )
}

fn location(states: &SurfaceData, parent: Location, depth: usize) -> Option<Location> {
    if depth == 0 {
        return Some(parent);
    }
    let delta = states
        .cached_state
        .get::<SubsurfaceCachedState>()
        .current()
        .location;
    Some(
        (
            parent.x.checked_add(delta.x)?,
            parent.y.checked_add(delta.y)?,
        )
            .into(),
    )
}

pub(crate) fn headless_surface_tree(root: &WlSurface) -> Option<Vec<(WlSurface, Location)>> {
    let mut entries = Vec::new();
    let mut visited = 0;
    let mut valid = true;
    with_surface_tree_upward(
        root,
        (Location::default(), 0usize),
        |_, states, &(parent, depth)| {
            visited += 1;
            if visited > 256 || depth > 32 {
                valid = false;
                return TraversalAction::Break;
            }
            if !mapped(states) {
                return TraversalAction::SkipChildren;
            }
            let Some(loc) = location(states, parent, depth) else {
                valid = false;
                return TraversalAction::Break;
            };
            TraversalAction::DoChildren((loc, depth + 1))
        },
        |surface, states, &(parent, depth)| {
            // Smithay also visits the node whose children were skipped.
            if mapped(states)
                && let Some(loc) = location(states, parent, depth)
            {
                entries.push((surface.clone(), loc));
            }
        },
        |_, _, _| true,
    );
    (valid && !entries.is_empty()).then_some(entries)
}

#[derive(PartialEq)]
enum InputRegion {
    Unrestricted,
    Bounded(Vec<(bool, Rectangle<i32, Logical>)>),
    Oversized,
}

impl InputRegion {
    fn read(region: Option<&RegionAttributes>) -> Self {
        let Some(region) = region else {
            return Self::Unrestricted;
        };
        if region.rects.len() > 256 {
            return Self::Oversized;
        }
        Self::Bounded(
            region
                .rects
                .iter()
                .map(|(kind, rect)| (matches!(kind, RectangleKind::Add), *rect))
                .collect(),
        )
    }
}

#[derive(PartialEq)]
struct Layer {
    id: ObjectId,
    parent: Option<ObjectId>,
    location: Location,
    commit: u64,
    scale: i32,
    transform: Transform,
    input_region: InputRegion,
    crop: Option<Rectangle<f64, Logical>>,
    destination: Option<Size<i32, Logical>>,
}

impl Layer {
    fn read((surface, location): (WlSurface, Location)) -> Self {
        let parent = get_parent(&surface).map(|s| s.id());
        let commit = crate::state::surface_content_commit_seq(&surface);
        with_states(&surface, |states| {
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            let attrs = attrs.current();
            let viewport = *states.cached_state.get::<ViewportCachedState>().current();
            Self {
                input_region: InputRegion::read(attrs.input_region.as_ref()),
                id: surface.id(),
                parent,
                location,
                commit,
                scale: attrs.buffer_scale,
                transform: attrs.buffer_transform,
                crop: viewport.src,
                destination: viewport.dst,
            }
        })
    }
}

#[derive(Default)]
struct Frame {
    id: u64,
    layers: Vec<Layer>,
}

pub(crate) struct HeadlessFrame {
    pub(crate) id: u64,
    pub(crate) input_regions_complete: bool,
}

pub(crate) fn headless_frame(root: &WlSurface) -> Option<HeadlessFrame> {
    let layers: Vec<_> = super::headless_surface_tree(root)?
        .into_iter()
        .map(Layer::read)
        .collect();
    let root_seq = crate::state::surface_content_commit_seq(root);
    with_states(root, |states| {
        let frame = states.data_map.get_or_insert(RefCell::<Frame>::default);
        let mut frame = frame.borrow_mut();
        if frame.layers != layers {
            frame.id = frame.id.checked_add(1)?.max(root_seq);
            frame.layers = layers;
        }
        Some(HeadlessFrame {
            id: frame.id,
            input_regions_complete: frame
                .layers
                .iter()
                .all(|layer| layer.input_region != InputRegion::Oversized),
        })
    })
}
