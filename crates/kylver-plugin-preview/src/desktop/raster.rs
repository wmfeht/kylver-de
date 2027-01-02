// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use kylver_core::desktop_widgets::mesh::{MAX_RASTER_DIM, MeshGrid};
use kylver_core::desktop_widgets::mesh_solve::RasterOptions;
use kylver_shell_ui::CachedPixels;
use rune::Pixels;

const MAX_CACHE_ENTRIES: usize = 32;

#[derive(Clone, Copy)]
pub struct MeshTileRequest<'a> {
    pub grid: &'a MeshGrid,
    pub logical_size: (f32, f32),
    pub scale: f32,
    pub opacity: f32,
    pub circle_mask: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MeshCacheKey {
    width: u32,
    height: u32,
    opacity_q: u32,
    rows: usize,
    cols: usize,
    points_hash: u64,
    circle_mask: bool,
}

impl MeshCacheKey {
    fn from_request(req: MeshTileRequest<'_>, size: (u32, u32)) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for p in req.grid.points() {
            (p.x * 10_000.0).round().to_bits().hash(&mut hasher);
            (p.y * 10_000.0).round().to_bits().hash(&mut hasher);
            p.color.to_rgba8().hash(&mut hasher);
        }
        Self {
            width: size.0,
            height: size.1,
            opacity_q: (req.opacity.clamp(0.0, 1.0) * 10_000.0).round() as u32,
            rows: req.grid.rows(),
            cols: req.grid.cols(),
            points_hash: hasher.finish(),
            circle_mask: req.circle_mask,
        }
    }
}

#[derive(Clone, Default)]
pub struct MeshTileCache {
    inner: Arc<Mutex<HashMap<MeshCacheKey, Pixels>>>,
    raster_count: Arc<std::sync::atomic::AtomicU64>,
}

impl MeshTileCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn raster_count(&self) -> u64 {
        self.raster_count.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[must_use]
    pub fn get_or_rasterize(&self, req: MeshTileRequest<'_>) -> Option<Pixels> {
        let width = clamp_physical_dim(req.logical_size.0, req.scale);
        let height = clamp_physical_dim(req.logical_size.1, req.scale);
        let key = MeshCacheKey::from_request(req, (width, height));
        {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.get(&key) {
                return Some(cached.clone());
            }
        }
        let mut rgba = req
            .grid
            .rasterize_rgba8(RasterOptions {
                width,
                height,
                opacity: req.opacity.clamp(0.0, 1.0),
                dither: true,
            })
            .ok()?;
        if req.circle_mask {
            apply_circle_alpha_mask(&mut rgba, width, height);
        }
        let pixels = CachedPixels::new(width, height, Arc::from(rgba)).to_rune_pixels();
        self.raster_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key, pixels.clone());
        Some(pixels)
    }
}

#[must_use]
pub fn clamp_physical_dim(logical: f32, scale: f32) -> u32 {
    let raw = (logical.max(1.0) * scale.clamp(0.5, 4.0)).round();
    (raw as u32).clamp(1, MAX_RASTER_DIM)
}

fn apply_circle_alpha_mask(rgba: &mut [u8], width: u32, height: u32) {
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let r = cx.min(cy);
    for py in 0..height {
        let dy = py as f32 + 0.5 - cy;
        for px in 0..width {
            let dx = px as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (r - dist + 0.5).clamp(0.0, 1.0);
            if cov >= 1.0 {
                continue;
            }
            let idx = ((py * width + px) * 4) as usize;
            if idx + 3 < rgba.len() {
                rgba[idx + 3] = (f32::from(rgba[idx + 3]) * cov).round() as u8;
            }
        }
    }
}
