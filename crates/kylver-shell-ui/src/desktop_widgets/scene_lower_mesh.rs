// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::desktop_widgets::mesh::{MAX_RASTER_DIM, MeshGrid, MeshPoint};
use kylver_core::desktop_widgets::mesh_solve::RasterOptions;
use kylver_luau::desktop::DesktopPaint;
use kylver_protocol::desktop_widgets::{DesktopMeshRecord, MeshPointWire, WireRect};

pub const MAX_CACHED_MESH_TILES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedMeshTile {
    pub width: u32,
    pub height: u32,
    pub revision: u64,
    pub opacity_bits: u32,
    pub rgba: Vec<u8>,
}

pub struct TileRasterRequest<'a> {
    pub key: &'a str,
    pub revision: u64,
    pub grid: &'a MeshGrid,
    pub size: (u32, u32),
    pub opacity: f32,
}

pub struct MeshWireRequest {
    pub widget_slot: u16,
    pub mesh_index: u8,
    pub bounds: WireRect,
    pub clip_rect: WireRect,
    pub clip_radius: f32,
    pub opacity: f32,
}

#[derive(Debug, Clone, Default)]
pub struct CpuMeshTileCache {
    tiles: BTreeMap<String, CachedMeshTile>,
    insertion_order: Vec<String>,
}

impl CpuMeshTileCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_rasterize(
        &mut self,
        req: TileRasterRequest<'_>,
    ) -> Result<&CachedMeshTile, String> {
        let clamped_w = req.size.0.clamp(1, MAX_RASTER_DIM);
        let clamped_h = req.size.1.clamp(1, MAX_RASTER_DIM);
        let opacity = req.opacity.clamp(0.0, 1.0);
        let opacity_bits = opacity.to_bits();
        let needs_raster = self.tiles.get(req.key).is_none_or(|tile| {
            tile.revision != req.revision
                || tile.width != clamped_w
                || tile.height != clamped_h
                || tile.opacity_bits != opacity_bits
        });
        if needs_raster {
            let opts = RasterOptions {
                width: clamped_w,
                height: clamped_h,
                opacity,
                dither: false,
            };
            let rgba = req
                .grid
                .rasterize_rgba8(opts)
                .map_err(|err| format!("mesh rasterize failed: {err:?}"))?;
            self.insert_bounded(
                req.key.to_owned(),
                CachedMeshTile {
                    width: clamped_w,
                    height: clamped_h,
                    revision: req.revision,
                    opacity_bits,
                    rgba,
                },
            );
        }
        Ok(self.tiles.get(req.key).expect("tile just inserted"))
    }

    fn insert_bounded(&mut self, key: String, tile: CachedMeshTile) {
        self.tiles.remove(&key);
        self.insertion_order.retain(|existing| existing != &key);
        while self.tiles.len() >= MAX_CACHED_MESH_TILES && !self.insertion_order.is_empty() {
            let oldest = self.insertion_order.remove(0);
            self.tiles.remove(&oldest);
        }
        self.insertion_order.push(key.clone());
        self.tiles.insert(key, tile);
    }

    pub fn retain_keys(&mut self, keep: impl Fn(&str) -> bool) {
        self.tiles.retain(|k, _| keep(k));
        self.insertion_order.retain(|k| self.tiles.contains_key(k));
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }
}

#[must_use]
pub fn mesh_paint_to_wire(paint: &DesktopPaint, req: MeshWireRequest) -> Option<DesktopMeshRecord> {
    let DesktopPaint::Mesh(grid) = paint else {
        return None;
    };
    let points: Vec<MeshPointWire> = grid
        .points()
        .iter()
        .map(|p: &MeshPoint| MeshPointWire {
            x: p.x,
            y: p.y,
            r: p.color.r,
            g: p.color.g,
            b: p.color.b,
            a: p.color.a,
        })
        .collect();
    Some(DesktopMeshRecord {
        widget_slot: req.widget_slot,
        mesh_index: req.mesh_index,
        rows: u8::try_from(grid.rows()).ok()?,
        cols: u8::try_from(grid.cols()).ok()?,
        bounds: req.bounds,
        clip_rect: req.clip_rect,
        clip_radius: req.clip_radius.max(0.0),
        opacity: req.opacity.clamp(0.0, 1.0),
        points,
    })
}
