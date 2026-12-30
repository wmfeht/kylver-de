// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap, VecDeque};

use kylver_core::{
    LayerAnchor, LayerArrangeInput, LayerExclusiveEdge, LayerKeyboardInteractivity, LayerLevel,
    LayerMargins, LayerSurfaceId, LogicalRectI32, OutputId, Size,
};
use kylver_protocol::ipc::LayerSurfaceSummary;
use smithay::{
    reexports::{
        wayland_protocols_wlr::layer_shell::v1::server::{
            zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
            zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
        },
        wayland_server::{
            DisplayHandle, WEnum, Weak,
            backend::{ClientId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::Serial,
};

mod handlers;
mod lifecycle;
pub(crate) use lifecycle::LayerCommitParams;
#[cfg(test)]
mod tests;

pub const LAYER_SURFACE_ROLE: &str = "zwlr_layer_surface_v1";

pub enum LayerSurfaceUserData {
    Active {
        id: LayerSurfaceId,
        wl_surface: WlSurface,
        shell: Weak<ZwlrLayerShellV1>,
    },
    Inert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingLayerState {
    pub layer: LayerLevel,
    pub anchor: LayerAnchor,
    pub desired_size: Size,
    pub exclusive_zone: i32,
    pub raw_exclusive_edge: u32,
    pub margin: LayerMargins,
    pub keyboard_interactivity: LayerKeyboardInteractivity,
}

impl PendingLayerState {
    #[must_use]
    pub fn new(layer: LayerLevel) -> Self {
        Self {
            layer,
            anchor: LayerAnchor::default(),
            desired_size: Size::new(0, 0),
            exclusive_zone: 0,
            raw_exclusive_edge: 0,
            margin: LayerMargins::default(),
            keyboard_interactivity: LayerKeyboardInteractivity::None,
        }
    }

    #[must_use]
    pub fn affects_layout(&self, other: &Self) -> bool {
        self.layer != other.layer
            || self.anchor != other.anchor
            || self.desired_size != other.desired_size
            || self.exclusive_zone != other.exclusive_zone
            || self.raw_exclusive_edge != other.raw_exclusive_edge
            || self.margin != other.margin
    }
}

pub struct LayerSurfaceRecord {
    pub id: LayerSurfaceId,
    pub wl_surface: WlSurface,
    pub shell_surface: ZwlrLayerSurfaceV1,
    pub surface_id: ObjectId,
    pub client_id: ClientId,
    pub output_id: OutputId,
    pub namespace: String,
    pub pending: PendingLayerState,
    pub current: PendingLayerState,
    pub exclusive_edge: Option<LayerExclusiveEdge>,
    pub geometry: LogicalRectI32,
    pub committed_size: Option<Size>,
    pub last_configured_size: Option<Size>,
    pub pending_configures: VecDeque<(Serial, Size)>,
    pub initial_configure_sent: bool,
    pub acked: bool,
    pub mapped: bool,
    pub mapped_order: u64,
    pub inert: bool,
}

impl LayerSurfaceRecord {
    #[must_use]
    pub fn to_arrange_input(&self) -> LayerArrangeInput {
        LayerArrangeInput {
            id: self.id,
            mapped: self.mapped && !self.inert,
            layer: self.current.layer,
            anchor: self.current.anchor,
            desired_size: self.current.desired_size,
            committed_size: self.committed_size,
            exclusive_zone: self.current.exclusive_zone,
            exclusive_edge: self.exclusive_edge,
            margin: self.current.margin,
        }
    }

    #[must_use]
    pub fn is_visible(&self, has_fullscreen_on_output: bool) -> bool {
        self.mapped
            && !self.inert
            && (self.current.layer == LayerLevel::Overlay || !has_fullscreen_on_output)
    }

    #[must_use]
    pub fn to_summary(&self, output_name: String) -> LayerSurfaceSummary {
        LayerSurfaceSummary {
            id: self.id.0,
            namespace: self.namespace.clone(),
            layer: layer_level_name(self.current.layer).to_owned(),
            output_name,
            mapped: self.mapped && !self.inert,
            x: self.geometry.x,
            y: self.geometry.y,
            width: self.geometry.width,
            height: self.geometry.height,
            exclusive_zone: self.current.exclusive_zone,
            keyboard_interactivity: keyboard_interactivity_name(
                self.current.keyboard_interactivity,
            )
            .to_owned(),
        }
    }
}

pub struct LayerShellRuntime {
    next_id: u64,
    next_mapped_order: u64,
    records: BTreeMap<LayerSurfaceId, LayerSurfaceRecord>,
    surface_index: HashMap<ObjectId, LayerSurfaceId>,
}

impl Default for LayerShellRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl LayerShellRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            next_mapped_order: 1,
            records: BTreeMap::new(),
            surface_index: HashMap::new(),
        }
    }

    pub fn allocate_id(&mut self) -> LayerSurfaceId {
        let id = LayerSurfaceId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    pub fn next_mapped_order(&mut self) -> u64 {
        let order = self.next_mapped_order;
        self.next_mapped_order = self.next_mapped_order.saturating_add(1);
        order
    }

    pub fn insert(&mut self, record: LayerSurfaceRecord) {
        let id = record.id;
        let surface_id = record.surface_id.clone();
        self.surface_index.insert(surface_id, id);
        self.records.insert(id, record);
    }

    pub fn remove(&mut self, id: LayerSurfaceId) -> Option<LayerSurfaceRecord> {
        let removed = self.records.remove(&id)?;
        if self.surface_index.get(&removed.surface_id) == Some(&id) {
            self.surface_index.remove(&removed.surface_id);
        }
        Some(removed)
    }

    #[must_use]
    pub fn record(&self, id: LayerSurfaceId) -> Option<&LayerSurfaceRecord> {
        self.records.get(&id)
    }

    #[must_use]
    pub fn record_mut(&mut self, id: LayerSurfaceId) -> Option<&mut LayerSurfaceRecord> {
        self.records.get_mut(&id)
    }

    #[must_use]
    pub fn record_for_surface(&self, surface_id: &ObjectId) -> Option<&LayerSurfaceRecord> {
        let id = self.surface_index.get(surface_id)?;
        self.records.get(id)
    }

    #[must_use]
    pub fn record_for_surface_mut(
        &mut self,
        surface_id: &ObjectId,
    ) -> Option<&mut LayerSurfaceRecord> {
        let id = *self.surface_index.get(surface_id)?;
        self.records.get_mut(&id)
    }

    #[must_use]
    pub fn contains_root(&self, surface_id: &ObjectId) -> bool {
        self.surface_index.contains_key(surface_id)
    }

    pub fn all_surfaces(&self) -> impl Iterator<Item = &LayerSurfaceRecord> {
        self.records.values()
    }

    pub fn all_surfaces_for_output(
        &self,
        output_id: OutputId,
    ) -> impl Iterator<Item = &LayerSurfaceRecord> {
        self.records
            .values()
            .filter(move |r| r.output_id == output_id)
    }

    pub fn all_mapped_records(&self) -> impl Iterator<Item = &LayerSurfaceRecord> {
        self.records.values().filter(|r| r.mapped && !r.inert)
    }

    pub fn mapped_surfaces_for_output(
        &self,
        output_id: OutputId,
    ) -> impl Iterator<Item = &LayerSurfaceRecord> {
        self.records
            .values()
            .filter(move |r| r.mapped && !r.inert && r.output_id == output_id)
    }

    pub fn mapped_surfaces_for_output_and_layer(
        &self,
        output_id: OutputId,
        layer: LayerLevel,
    ) -> impl Iterator<Item = &LayerSurfaceRecord> {
        self.records.values().filter(move |r| {
            r.mapped && !r.inert && r.output_id == output_id && r.current.layer == layer
        })
    }

    #[must_use]
    pub fn has_mapped_surfaces_on_output(&self, output_id: OutputId) -> bool {
        self.mapped_surfaces_for_output(output_id).next().is_some()
    }

    #[must_use]
    pub fn has_mapped_underlay_on_output(&self, output_id: OutputId) -> bool {
        self.mapped_surfaces_for_output(output_id)
            .any(|r| matches!(r.current.layer, LayerLevel::Background | LayerLevel::Bottom))
    }

    #[must_use]
    pub fn has_exclusive_overlay_on_output(&self, output_id: OutputId) -> bool {
        self.mapped_surfaces_for_output(output_id).any(|r| {
            r.current.layer == LayerLevel::Overlay
                && r.current.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive
        })
    }

    #[must_use]
    pub fn has_mapped_overlay_on_output(&self, output_id: OutputId) -> bool {
        self.mapped_surfaces_for_output_and_layer(output_id, LayerLevel::Overlay)
            .next()
            .is_some()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    #[must_use]
    pub fn summaries(
        &self,
        mut output_name: impl FnMut(OutputId) -> String,
    ) -> Vec<LayerSurfaceSummary> {
        self.records
            .values()
            .map(|r| r.to_summary(output_name(r.output_id)))
            .collect()
    }

    #[must_use]
    pub fn exclusive_keyboard_candidate(
        &self,
        mut is_fullscreen_on: impl FnMut(OutputId) -> bool,
    ) -> Option<(LayerLevel, u64, WlSurface)> {
        self.all_mapped_records()
            .filter(|r| {
                r.current.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive
                    && match r.current.layer {
                        LayerLevel::Overlay => true,
                        LayerLevel::Top => !is_fullscreen_on(r.output_id),
                        LayerLevel::Background | LayerLevel::Bottom => false,
                    }
            })
            .max_by_key(|r| (layer_level_rank(r.current.layer), r.mapped_order))
            .map(|r| (r.current.layer, r.mapped_order, r.wl_surface.clone()))
    }
}

pub fn register_layer_shell_global(display_handle: &DisplayHandle) {
    let _ = display_handle.create_global::<crate::state::KylverState, ZwlrLayerShellV1, ()>(5, ());
}

#[must_use]
pub const fn layer_level_rank(layer: LayerLevel) -> u8 {
    match layer {
        LayerLevel::Background => 0,
        LayerLevel::Bottom => 1,
        LayerLevel::Top => 2,
        LayerLevel::Overlay => 3,
    }
}

#[must_use]
pub const fn layer_level_name(layer: LayerLevel) -> &'static str {
    match layer {
        LayerLevel::Background => "background",
        LayerLevel::Bottom => "bottom",
        LayerLevel::Top => "top",
        LayerLevel::Overlay => "overlay",
    }
}

#[must_use]
pub const fn keyboard_interactivity_name(mode: LayerKeyboardInteractivity) -> &'static str {
    match mode {
        LayerKeyboardInteractivity::None => "none",
        LayerKeyboardInteractivity::Exclusive => "exclusive",
        LayerKeyboardInteractivity::OnDemand => "on-demand",
    }
}

pub(crate) const fn parse_layer_level(
    raw: WEnum<zwlr_layer_shell_v1::Layer>,
) -> Option<LayerLevel> {
    match raw {
        WEnum::Value(zwlr_layer_shell_v1::Layer::Background) => Some(LayerLevel::Background),
        WEnum::Value(zwlr_layer_shell_v1::Layer::Bottom) => Some(LayerLevel::Bottom),
        WEnum::Value(zwlr_layer_shell_v1::Layer::Top) => Some(LayerLevel::Top),
        WEnum::Value(zwlr_layer_shell_v1::Layer::Overlay) => Some(LayerLevel::Overlay),
        _ => None,
    }
}

pub(crate) const fn anchor_raw_bits(raw: WEnum<zwlr_layer_surface_v1::Anchor>) -> u32 {
    match raw {
        WEnum::Value(value) => value.bits(),
        WEnum::Unknown(bits) => bits,
    }
}

pub(crate) const fn anchor_from_bits(bits: u32) -> LayerAnchor {
    LayerAnchor {
        top: bits & 1 != 0,
        bottom: bits & 2 != 0,
        left: bits & 4 != 0,
        right: bits & 8 != 0,
    }
}

pub(crate) const fn parse_keyboard_interactivity(
    raw: WEnum<zwlr_layer_surface_v1::KeyboardInteractivity>,
    resource_version: u32,
) -> Option<LayerKeyboardInteractivity> {
    match raw {
        WEnum::Value(zwlr_layer_surface_v1::KeyboardInteractivity::None) => {
            Some(LayerKeyboardInteractivity::None)
        }
        WEnum::Value(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive) => {
            Some(LayerKeyboardInteractivity::Exclusive)
        }
        WEnum::Value(zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand)
            if resource_version >= 4 =>
        {
            Some(LayerKeyboardInteractivity::OnDemand)
        }
        _ => None,
    }
}

pub(crate) const fn validate_exclusive_edge(
    raw: u32,
    anchor: LayerAnchor,
) -> Result<Option<LayerExclusiveEdge>, &'static str> {
    match raw {
        0 => Ok(None),
        1 if anchor.top => Ok(Some(LayerExclusiveEdge::Top)),
        2 if anchor.bottom => Ok(Some(LayerExclusiveEdge::Bottom)),
        4 if anchor.left => Ok(Some(LayerExclusiveEdge::Left)),
        8 if anchor.right => Ok(Some(LayerExclusiveEdge::Right)),
        1 | 2 | 4 | 8 => Err("exclusive edge must be present in surface anchors"),
        _ => Err("exclusive edge must specify at most one valid edge"),
    }
}
