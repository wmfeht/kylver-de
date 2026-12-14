//! XWayland (`X11`) window manager, override-redirect popup support, and bidirectional
//! Wayland ↔ X11 clipboard bridge for Steam, Proton/DXVK games, and legacy X11 apps.

use std::{
    collections::VecDeque,
    io::Write,
    os::fd::{AsFd, OwnedFd},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{Action, OutputId, Rect, ResizeEdges, WindowId};
use smithay::{
    reexports::{
        calloop::{EventLoop, RegistrationToken},
        wayland_server::{Client, Resource, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::{
        seat::WaylandFocus,
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
        },
        shell::xdg::ToplevelSurface,
        xwayland_keyboard_grab::XWaylandKeyboardGrabHandler,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
        xwm::{
            Reorder, ResizeEdge, WmWindowProperty, WmWindowType, XwmId,
            settings::Value as XSettingsValue,
        },
    },
};
use tracing::{debug, info, warn};

use crate::{
    cursor_theme::CursorThemeCache,
    focus::FocusTarget,
    session::{CommandRunner, SessionEnvSync, SystemCommandRunner},
    state::{KylverState, SelectionOrigin},
};

/// Standard XSETTINGS unscaled DPI value (`96 DPI * 1024 = 98_304`).
pub const XSETTINGS_UNSCALED_DPI: i32 = 98_304;

/// Policy controlling how the compositor maps XWayland output dimensions, window coordinates,
/// pointer coordinates, and XSETTINGS DPI hints from active Wayland outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XWaylandScaleMode {
    /// Gives every independent output its exact native oriented physical pixel resolution in
    /// XWayland (`zxdg_output_v1`) with per-output non-overlapping X11 pixel coordinates and 1:1
    /// per-output X11 ↔ logical mapping for windows, override-redirect popups, pointer input, and
    /// scene rendering (matching Hyprland's `force_zero_scaling`).
    ///
    /// On a mixed-scale setup (e.g. `1600×900 @ 1.0×` + `3840×2160 @ 1.5×`), X11 fullscreen games
    /// see `1600×900` on the first display and `3840×2160` on the second display — never inflated
    /// (`5120×2880`) and never downscaled (`2560×1440`).
    #[default]
    Native,
    /// Legacy uniform integer-ceil client scale (`ceil(max_scale_120 / 120.0)` clamped to
    /// `1.0..=4.0`) applied uniformly across all outputs via Smithay's `client_scale`.
    Auto,
    /// Forces legacy `1.0x` unscaled logical XWayland coordinates (outputs report logical size).
    Unscaled,
}

impl XWaylandScaleMode {
    /// Returns `true` when this mode exposes each independent output at its exact native physical
    /// pixel dimensions in a dedicated per-output [`XWaylandOutputSpace`] (keeping Smithay's
    /// uniform `client_scale` at `1.0`).
    #[must_use]
    pub const fn uses_per_output_native_space(self) -> bool {
        matches!(self, Self::Native)
    }
}

/// Computes the scalar XWayland scale factor from the maximum active output `max_scale_120`
/// (in 1/120th units) and the configured [`XWaylandScaleMode`].
///
/// Under [`XWaylandScaleMode::Auto`] and [`XWaylandScaleMode::Unscaled`], this value is applied
/// as Smithay's uniform `client_scale`. Under [`XWaylandScaleMode::Native`], per-output scaling is
/// handled by [`XWaylandOutputSpace`] while this helper still computes the exact fractional scale
/// (`max_scale_120 / 120.0`, clamped to `1.0..=4.0`) for fallback XSETTINGS DPI hints.
#[must_use]
pub fn compute_xwayland_scale(max_scale_120: u32, mode: XWaylandScaleMode) -> f64 {
    match mode {
        XWaylandScaleMode::Unscaled => 1.0,
        XWaylandScaleMode::Auto => (f64::from(max_scale_120.max(120)) / 120.0)
            .ceil()
            .clamp(1.0, 4.0),
        XWaylandScaleMode::Native => (f64::from(max_scale_120.max(120)) / 120.0).clamp(1.0, 4.0),
    }
}

/// Pure specification of one independent output for [`XWaylandOutputSpace`] construction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XWaylandOutputSpec {
    /// Stable compositor output identifier.
    pub output_id: OutputId,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` in compositor space.
    pub logical_rect: Rect,
    /// Native physical oriented pixel dimensions `(phys_w, phys_h)` (already reflecting
    /// 90°/270° rotation transforms).
    pub physical_size: (i32, i32),
    /// Output scale factor in 1/120th units (`>= 60`, e.g. `180` for `1.5×`).
    pub scale_120: u32,
}

/// One independent output's bidirectional mapping between compositor logical coordinates and
/// XWayland native physical pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct XWaylandOutputEntry {
    /// Stable compositor output identifier.
    pub output_id: OutputId,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` in compositor space.
    pub logical_rect: Rect,
    /// Non-overlapping native physical oriented rectangle `(x, y, phys_w, phys_h)` in X11 root
    /// pixel coordinates (advertised via `zxdg_output_v1` to XWayland).
    pub x11_rect: Rectangle<i32, Logical>,
    /// Exact horizontal X11-pixels-per-logical-unit ratio (`x11_w / logical_w`).
    pub scale_x: f64,
    /// Exact vertical X11-pixels-per-logical-unit ratio (`x11_h / logical_h`).
    pub scale_y: f64,
    /// Nominal output scale factor (`scale_120 / 120.0`).
    pub scale: f64,
}

/// Per-output physical X11 coordinate space laying out all independent outputs without overlap at
/// their exact native oriented pixel resolutions and providing exact bidirectional logical ↔ X11
/// coordinate conversion.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XWaylandOutputSpace {
    entries: Vec<XWaylandOutputEntry>,
}

const fn x11_rects_overlap(ax: i32, ay: i32, aw: i32, ah: i32, b: Rectangle<i32, Logical>) -> bool {
    ax < b.loc.x + b.size.w && b.loc.x < ax + aw && ay < b.loc.y + b.size.h && b.loc.y < ay + ah
}

fn point_to_rect_dist_sq(px: f64, py: f64, rx: f64, ry: f64, rw: f64, rh: f64) -> f64 {
    let cx = px.clamp(rx, rx + rw);
    let cy = py.clamp(ry, ry + rh);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy
}

fn rect_intersection_area(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    let x0 = ax.max(bx);
    let y0 = ay.max(by);
    let x1 = (ax + aw).min(bx + bw);
    let y1 = (ay + ah).min(by + bh);
    if x1 > x0 && y1 > y0 {
        (x1 - x0) * (y1 - y0)
    } else {
        0.0
    }
}

impl XWaylandOutputSpace {
    /// Builds an [`XWaylandOutputSpace`] from all independent enabled outputs in `outputs`.
    #[must_use]
    pub fn from_registry(outputs: &crate::output_registry::OutputRegistry) -> Self {
        let specs: Vec<XWaylandOutputSpec> = outputs
            .iter()
            .filter(|out| out.is_independent())
            .map(|out| {
                let raw_w = i32::try_from(out.info.width.max(1)).unwrap_or(1);
                let raw_h = i32::try_from(out.info.height.max(1)).unwrap_or(1);
                let physical_size = if out.info.transform % 2 == 1 {
                    (raw_h, raw_w)
                } else {
                    (raw_w, raw_h)
                };
                XWaylandOutputSpec {
                    output_id: out.id,
                    logical_rect: out.logical_rect,
                    physical_size,
                    scale_120: out.info.scale_120.max(60),
                }
            })
            .collect();
        Self::from_specs(&specs)
    }

    /// Builds a deterministic, non-overlapping, non-negative X11 physical output layout from pure
    /// [`XWaylandOutputSpec`] entries, preserving left-to-right and top-to-bottom adjacency.
    #[must_use]
    pub fn from_specs(specs: &[XWaylandOutputSpec]) -> Self {
        if specs.is_empty() {
            return Self::default();
        }

        let mut sorted: Vec<XWaylandOutputSpec> = specs.to_vec();
        sorted.sort_by_key(|s| {
            (
                s.logical_rect.x.round() as i32,
                s.logical_rect.y.round() as i32,
                s.output_id.0,
            )
        });

        let min_lx = sorted
            .iter()
            .map(|s| s.logical_rect.x.round() as i32)
            .min()
            .unwrap_or(0);
        let min_ly = sorted
            .iter()
            .map(|s| s.logical_rect.y.round() as i32)
            .min()
            .unwrap_or(0);

        let mut placed: Vec<XWaylandOutputEntry> = Vec::with_capacity(sorted.len());
        for spec in sorted {
            let pw = spec.physical_size.0.max(1);
            let ph = spec.physical_size.1.max(1);
            let lx = spec.logical_rect.x.round() as i32;
            let ly = spec.logical_rect.y.round() as i32;
            let lw = (spec.logical_rect.width.round() as i32).max(1);
            let lh = (spec.logical_rect.height.round() as i32).max(1);

            let mut left_bound: Option<i32> = None;
            let mut top_bound: Option<i32> = None;
            for prev in &placed {
                let prev_lx = prev.logical_rect.x.round() as i32;
                let prev_ly = prev.logical_rect.y.round() as i32;
                let prev_lw = (prev.logical_rect.width.round() as i32).max(1);
                let prev_lh = (prev.logical_rect.height.round() as i32).max(1);
                let v_overlap = ly < prev_ly + prev_lh && prev_ly < ly + lh;
                let h_overlap = lx < prev_lx + prev_lw && prev_lx < lx + lw;
                if prev_lx + prev_lw <= lx + 1 && v_overlap {
                    let gap = (lx - (prev_lx + prev_lw)).max(0);
                    let req_x = prev
                        .x11_rect
                        .loc
                        .x
                        .saturating_add(prev.x11_rect.size.w)
                        .saturating_add(gap);
                    left_bound = Some(left_bound.map_or(req_x, |cur| cur.max(req_x)));
                }
                if prev_ly + prev_lh <= ly + 1 && h_overlap {
                    let gap = (ly - (prev_ly + prev_lh)).max(0);
                    let req_y = prev
                        .x11_rect
                        .loc
                        .y
                        .saturating_add(prev.x11_rect.size.h)
                        .saturating_add(gap);
                    top_bound = Some(top_bound.map_or(req_y, |cur| cur.max(req_y)));
                }
            }

            let mut cand_x = left_bound.unwrap_or(lx.saturating_sub(min_lx));
            let mut cand_y = top_bound.unwrap_or(ly.saturating_sub(min_ly));

            // Strictly eliminate any residual overlap against previously placed outputs.
            while let Some(collider) = placed
                .iter()
                .find(|p| x11_rects_overlap(cand_x, cand_y, pw, ph, p.x11_rect))
            {
                let dx = (f64::from(spec.logical_rect.x)
                    + f64::from(spec.logical_rect.width) * 0.5)
                    - (f64::from(collider.logical_rect.x)
                        + f64::from(collider.logical_rect.width) * 0.5);
                let dy = (f64::from(spec.logical_rect.y)
                    + f64::from(spec.logical_rect.height) * 0.5)
                    - (f64::from(collider.logical_rect.y)
                        + f64::from(collider.logical_rect.height) * 0.5);
                if dx.abs() >= dy.abs() {
                    cand_x = collider
                        .x11_rect
                        .loc
                        .x
                        .saturating_add(collider.x11_rect.size.w);
                } else {
                    cand_y = collider
                        .x11_rect
                        .loc
                        .y
                        .saturating_add(collider.x11_rect.size.h);
                }
            }

            let logical_w = f64::from(spec.logical_rect.width.max(1.0));
            let logical_h = f64::from(spec.logical_rect.height.max(1.0));
            let scale_x = f64::from(pw) / logical_w;
            let scale_y = f64::from(ph) / logical_h;
            let scale = f64::from(spec.scale_120.max(60)) / 120.0;

            placed.push(XWaylandOutputEntry {
                output_id: spec.output_id,
                logical_rect: spec.logical_rect,
                x11_rect: Rectangle::new((cand_x, cand_y).into(), (pw, ph).into()),
                scale_x,
                scale_y,
                scale,
            });
        }

        // Normalize bounding origin to `(0, 0)` so all X11 CRTC positions are non-negative.
        let min_xx = placed.iter().map(|e| e.x11_rect.loc.x).min().unwrap_or(0);
        let min_xy = placed.iter().map(|e| e.x11_rect.loc.y).min().unwrap_or(0);
        if min_xx != 0 || min_xy != 0 {
            for entry in &mut placed {
                entry.x11_rect.loc.x = entry.x11_rect.loc.x.saturating_sub(min_xx);
                entry.x11_rect.loc.y = entry.x11_rect.loc.y.saturating_sub(min_xy);
            }
        }

        Self { entries: placed }
    }

    /// Returns all mapped independent outputs in XWayland pixel space.
    #[must_use]
    pub fn entries(&self) -> &[XWaylandOutputEntry] {
        &self.entries
    }

    /// Looks up the XWayland output entry for `output_id`.
    #[must_use]
    pub fn entry_for_output(&self, output_id: OutputId) -> Option<&XWaylandOutputEntry> {
        self.entries.iter().find(|e| e.output_id == output_id)
    }

    /// Finds the output entry containing logical point `(px, py)`, falling back to the nearest
    /// output entry when outside all output rectangles.
    #[must_use]
    pub fn entry_for_logical_point(&self, px: f64, py: f64) -> Option<&XWaylandOutputEntry> {
        if let Some(hit) = self.entries.iter().find(|e| {
            let rx = f64::from(e.logical_rect.x);
            let ry = f64::from(e.logical_rect.y);
            let rw = f64::from(e.logical_rect.width.max(1.0));
            let rh = f64::from(e.logical_rect.height.max(1.0));
            px >= rx && py >= ry && px < rx + rw && py < ry + rh
        }) {
            return Some(hit);
        }
        self.entries.iter().min_by(|a, b| {
            let da = point_to_rect_dist_sq(
                px,
                py,
                f64::from(a.logical_rect.x),
                f64::from(a.logical_rect.y),
                f64::from(a.logical_rect.width.max(1.0)),
                f64::from(a.logical_rect.height.max(1.0)),
            );
            let db = point_to_rect_dist_sq(
                px,
                py,
                f64::from(b.logical_rect.x),
                f64::from(b.logical_rect.y),
                f64::from(b.logical_rect.width.max(1.0)),
                f64::from(b.logical_rect.height.max(1.0)),
            );
            da.total_cmp(&db)
        })
    }

    /// Finds the output entry with the largest overlap against logical `rect`, falling back to
    /// the entry nearest its center.
    #[must_use]
    pub fn entry_for_logical_rect(&self, rect: Rect) -> Option<&XWaylandOutputEntry> {
        let rx = f64::from(rect.x);
        let ry = f64::from(rect.y);
        let rw = f64::from(rect.width.max(1.0));
        let rh = f64::from(rect.height.max(1.0));
        let mut best: Option<(&XWaylandOutputEntry, f64)> = None;
        for entry in &self.entries {
            let area = rect_intersection_area(
                (rx, ry, rw, rh),
                (
                    f64::from(entry.logical_rect.x),
                    f64::from(entry.logical_rect.y),
                    f64::from(entry.logical_rect.width.max(1.0)),
                    f64::from(entry.logical_rect.height.max(1.0)),
                ),
            );
            if area > 0.0 && best.is_none_or(|(_, best_area)| area > best_area) {
                best = Some((entry, area));
            }
        }
        best.map(|(e, _)| e)
            .or_else(|| self.entry_for_logical_point(rx + rw * 0.5, ry + rh * 0.5))
    }

    /// Finds the output entry containing X11 pixel point `(x, y)`, falling back to the nearest
    /// output entry when outside all X11 output rectangles.
    #[must_use]
    pub fn entry_for_x11_point(&self, x: f64, y: f64) -> Option<&XWaylandOutputEntry> {
        if let Some(hit) = self.entries.iter().find(|e| {
            let rx = f64::from(e.x11_rect.loc.x);
            let ry = f64::from(e.x11_rect.loc.y);
            let rw = f64::from(e.x11_rect.size.w.max(1));
            let rh = f64::from(e.x11_rect.size.h.max(1));
            x >= rx && y >= ry && x < rx + rw && y < ry + rh
        }) {
            return Some(hit);
        }
        self.entries.iter().min_by(|a, b| {
            let da = point_to_rect_dist_sq(
                x,
                y,
                f64::from(a.x11_rect.loc.x),
                f64::from(a.x11_rect.loc.y),
                f64::from(a.x11_rect.size.w.max(1)),
                f64::from(a.x11_rect.size.h.max(1)),
            );
            let db = point_to_rect_dist_sq(
                x,
                y,
                f64::from(b.x11_rect.loc.x),
                f64::from(b.x11_rect.loc.y),
                f64::from(b.x11_rect.size.w.max(1)),
                f64::from(b.x11_rect.size.h.max(1)),
            );
            da.total_cmp(&db)
        })
    }

    /// Finds the output entry with the largest overlap against X11 pixel `rect`, falling back to
    /// the entry nearest its center.
    #[must_use]
    pub fn entry_for_x11_rect(
        &self,
        rect: Rectangle<i32, Logical>,
    ) -> Option<&XWaylandOutputEntry> {
        let rx = f64::from(rect.loc.x);
        let ry = f64::from(rect.loc.y);
        let rw = f64::from(rect.size.w.max(1));
        let rh = f64::from(rect.size.h.max(1));
        let mut best: Option<(&XWaylandOutputEntry, f64)> = None;
        for entry in &self.entries {
            let area = rect_intersection_area(
                (rx, ry, rw, rh),
                (
                    f64::from(entry.x11_rect.loc.x),
                    f64::from(entry.x11_rect.loc.y),
                    f64::from(entry.x11_rect.size.w.max(1)),
                    f64::from(entry.x11_rect.size.h.max(1)),
                ),
            );
            if area > 0.0 && best.is_none_or(|(_, best_area)| area > best_area) {
                best = Some((entry, area));
            }
        }
        best.map(|(e, _)| e)
            .or_else(|| self.entry_for_x11_point(rx + rw * 0.5, ry + rh * 0.5))
    }

    /// Maps a compositor logical rectangle `rect` into X11 physical pixel coordinates on
    /// `preferred_output` (falling back to the output overlapping `rect`).
    ///
    /// Edge-based rounding (`round(x1) - round(x0)`) guarantees that fullscreen and adjacent tiled
    /// windows align exactly with native output boundaries without 1px gaps or overflows.
    #[must_use]
    pub fn logical_rect_to_x11(
        &self,
        rect: Rect,
        preferred_output: Option<OutputId>,
    ) -> Rectangle<i32, Logical> {
        let Some(entry) = preferred_output
            .and_then(|oid| self.entry_for_output(oid))
            .or_else(|| self.entry_for_logical_rect(rect))
        else {
            return Rectangle::new(
                (rect.x.round() as i32, rect.y.round() as i32).into(),
                (
                    (rect.width.round() as i32).max(1),
                    (rect.height.round() as i32).max(1),
                )
                    .into(),
            );
        };
        let x0 = f64::from(entry.x11_rect.loc.x)
            + (f64::from(rect.x) - f64::from(entry.logical_rect.x)) * entry.scale_x;
        let y0 = f64::from(entry.x11_rect.loc.y)
            + (f64::from(rect.y) - f64::from(entry.logical_rect.y)) * entry.scale_y;
        let x1 = f64::from(entry.x11_rect.loc.x)
            + (f64::from(rect.x + rect.width.max(1.0)) - f64::from(entry.logical_rect.x))
                * entry.scale_x;
        let y1 = f64::from(entry.x11_rect.loc.y)
            + (f64::from(rect.y + rect.height.max(1.0)) - f64::from(entry.logical_rect.y))
                * entry.scale_y;
        let ix0 = x0.round() as i32;
        let iy0 = y0.round() as i32;
        let iw = (x1.round() as i32 - ix0).max(1);
        let ih = (y1.round() as i32 - iy0).max(1);
        Rectangle::new((ix0, iy0).into(), (iw, ih).into())
    }

    /// Maps an X11 physical pixel rectangle `rect` back into compositor logical coordinates.
    ///
    /// Selects the output containing `rect` in X11 space (preferring `preferred_output` only when
    /// `rect` does not intersect any other output or when `preferred_output` itself contains
    /// `rect`), ensuring menus and floating requests map accurately on their actual output.
    #[must_use]
    pub fn x11_rect_to_logical(
        &self,
        rect: Rectangle<i32, Logical>,
        preferred_output: Option<OutputId>,
    ) -> Rect {
        let hit_entry = self.entry_for_x11_rect(rect);
        let entry = match (
            preferred_output.and_then(|oid| self.entry_for_output(oid)),
            hit_entry,
        ) {
            (Some(pref), Some(hit)) => {
                // Keep `preferred_output` when `rect` overlaps it, or when `rect` is outside all
                // X11 outputs; switch to `hit` when the X11 rect genuinely lives on another output.
                let pref_area = rect_intersection_area(
                    (
                        f64::from(rect.loc.x),
                        f64::from(rect.loc.y),
                        f64::from(rect.size.w.max(1)),
                        f64::from(rect.size.h.max(1)),
                    ),
                    (
                        f64::from(pref.x11_rect.loc.x),
                        f64::from(pref.x11_rect.loc.y),
                        f64::from(pref.x11_rect.size.w.max(1)),
                        f64::from(pref.x11_rect.size.h.max(1)),
                    ),
                );
                if pref_area > 0.0 {
                    Some(pref)
                } else {
                    Some(hit)
                }
            }
            (Some(pref), None) => Some(pref),
            (None, hit) => hit,
        };

        let Some(entry) = entry else {
            return Rect::new(
                rect.loc.x as f32,
                rect.loc.y as f32,
                rect.size.w.max(1) as f32,
                rect.size.h.max(1) as f32,
            );
        };
        let lx = f64::from(entry.logical_rect.x)
            + f64::from(rect.loc.x - entry.x11_rect.loc.x) / entry.scale_x;
        let ly = f64::from(entry.logical_rect.y)
            + f64::from(rect.loc.y - entry.x11_rect.loc.y) / entry.scale_y;
        let lw = (f64::from(rect.size.w.max(1)) / entry.scale_x).max(1.0);
        let lh = (f64::from(rect.size.h.max(1)) / entry.scale_y).max(1.0);
        Rect::new(lx as f32, ly as f32, lw as f32, lh as f32)
    }

    /// Converts an X11 physical pixel `(width, height)` size on `preferred_output` into rounded
    /// logical dimensions (preserving `0` for unconstrained hints when `preserve_zero` is `true`).
    #[must_use]
    pub fn x11_size_to_logical(
        &self,
        width: i32,
        height: i32,
        preferred_output: Option<OutputId>,
        preserve_zero: bool,
    ) -> (i32, i32) {
        let Some(entry) = preferred_output
            .and_then(|oid| self.entry_for_output(oid))
            .or_else(|| self.entries.first())
        else {
            return (width, height);
        };
        let map_dim = |v: i32, s: f64| -> i32 {
            if preserve_zero && v <= 0 {
                0
            } else {
                (f64::from(v.max(1)) / s).round().max(1.0) as i32
            }
        };
        (
            map_dim(width, entry.scale_x),
            map_dim(height, entry.scale_y),
        )
    }
}

/// Computes XSETTINGS DPI hints `(xft_dpi, gdk_window_scaling_factor, gdk_unscaled_dpi)` for an
/// effective XWayland `scale` factor (clamped to `1.0..=4.0`; non-finite values default to `1.0`).
#[must_use]
pub fn xft_dpi_for_scale(scale: f64) -> (i32, i32, i32) {
    let sanitized = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let xft_dpi = (96.0 * sanitized * 1024.0).round() as i32;
    let gdk_scale = (sanitized.round() as i32).clamp(1, 4);
    (xft_dpi, gdk_scale, XSETTINGS_UNSCALED_DPI)
}

/// Unified managed toplevel window backed by either native Wayland (`xdg_toplevel`) or XWayland
/// (`X11Surface`).
#[derive(Debug, Clone)]
pub enum ManagedWindow {
    /// Native Wayland `xdg_toplevel`.
    Wayland(ToplevelSurface),
    /// XWayland-managed `X11Surface` (e.g. Steam, Proton games, legacy X11 apps).
    X11(X11Surface),
}

impl ManagedWindow {
    /// Returns the underlying `wl_surface` when currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(t) => Some(t.wl_surface().clone()),
            Self::X11(x) => x.wl_surface(),
        }
    }

    /// Returns the native `xdg_toplevel`, if this is a Wayland window.
    #[must_use]
    pub const fn as_wayland(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Wayland(t) => Some(t),
            Self::X11(_) => None,
        }
    }

    /// Returns the `X11Surface`, if this is an XWayland window.
    #[must_use]
    pub const fn as_x11(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11(x) => Some(x),
        }
    }
}

/// Returns `true` when a managed X11/XWayland window should be marked with `_NET_WM_STATE_HIDDEN`
/// (via [`X11Surface::set_suspended`]) so off-workspace X11 clients such as Chromium/CEF
/// (`steamwebhelper`) stop rendering at display cadence while hidden.
///
/// An X11 window is hidden only when all of the following hold:
/// 1. It is not visible on any active workspace (including multi-monitor secondary workspaces and
///    workspace slide transitions),
/// 2. Overview mode is not active (so overview thumbnails render live frames), and
/// 3. It is not actively captured via `ext-image-copy-capture-v1` or native single-window screen
///    recording.
#[must_use]
pub const fn should_hide_x11_window(
    window_visible: bool,
    overview_active: bool,
    actively_captured: bool,
) -> bool {
    !window_visible && !overview_active && !actively_captured
}

/// Returns `Some(desired_hidden)` when `_NET_WM_STATE_HIDDEN` needs to transition from
/// `currently_hidden` to `desired_hidden`, or `None` when the window already matches the desired
/// state (preventing redundant X11 `_NET_WM_STATE` property writes).
#[must_use]
pub const fn x11_hidden_transition(currently_hidden: bool, desired_hidden: bool) -> Option<bool> {
    if currently_hidden == desired_hidden {
        None
    } else {
        Some(desired_hidden)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TrackedWaylandSelection {
    mimes: Option<Vec<String>>,
    advertised_while_xwayland_focused: bool,
}

/// Tracks the latest Wayland-side (live Wayland client or compositor-persisted) clipboard and
/// primary selection MIME types so that when keyboard focus transitions to an XWayland surface,
/// selections originally copied while a non-XWayland surface was focused can be re-advertised to
/// `X11Wm::new_selection` while `allow_selection_access` permits reading.
///
/// Guards against X11 ping-pong loops by clearing tracked MIME types whenever XWayland itself owns
/// a selection and deduplicating re-advertisements once already sent while XWayland holds focus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XWaylandSelectionBridge {
    clipboard: TrackedWaylandSelection,
    primary: TrackedWaylandSelection,
}

impl XWaylandSelectionBridge {
    /// Creates an empty [`XWaylandSelectionBridge`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    const fn slot(&self, target: SelectionTarget) -> &TrackedWaylandSelection {
        match target {
            SelectionTarget::Clipboard => &self.clipboard,
            SelectionTarget::Primary => &self.primary,
        }
    }

    const fn slot_mut(&mut self, target: SelectionTarget) -> &mut TrackedWaylandSelection {
        match target {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        }
    }

    /// Records a Wayland-owned or compositor-persisted selection update for `target`.
    ///
    /// Empty or `None` MIME lists clear the slot so cleared selections are never re-advertised.
    /// `advertised_while_xwayland_focused` should be `true` only if `X11Wm::new_selection` already
    /// succeeded while keyboard focus belonged to the XWayland client.
    pub fn record_wayland_selection(
        &mut self,
        target: SelectionTarget,
        mimes: Option<Vec<String>>,
        advertised_while_xwayland_focused: bool,
    ) {
        let slot = self.slot_mut(target);
        match mimes {
            Some(list) if !list.is_empty() => {
                slot.mimes = Some(list);
                slot.advertised_while_xwayland_focused = advertised_while_xwayland_focused;
            }
            _ => {
                slot.mimes = None;
                slot.advertised_while_xwayland_focused = false;
            }
        }
    }

    /// Clears tracked Wayland MIME types for `target` because an X11 client now owns `target`,
    /// preventing any re-advertisement ping-pong loop back into XWayland.
    pub fn record_x11_selection(&mut self, target: SelectionTarget) {
        self.clear_selection(target);
    }

    /// Clears tracked Wayland MIME types for `target`.
    pub fn clear_selection(&mut self, target: SelectionTarget) {
        let slot = self.slot_mut(target);
        slot.mimes = None;
        slot.advertised_while_xwayland_focused = false;
    }

    /// Clears both clipboard and primary tracked selections (e.g. on session lock).
    pub fn clear_all(&mut self) {
        self.clear_selection(SelectionTarget::Clipboard);
        self.clear_selection(SelectionTarget::Primary);
    }

    /// Resets the `advertised_while_xwayland_focused` flags when `Xwayland` disconnects while
    /// preserving any surviving Wayland-side MIME lists so a respawned `Xwayland` receives them on
    /// focus.
    pub fn on_xwayland_disconnected(&mut self) {
        self.clipboard.advertised_while_xwayland_focused = false;
        self.primary.advertised_while_xwayland_focused = false;
    }

    /// Returns the currently tracked non-empty Wayland MIME list for `target`, if any.
    #[must_use]
    pub fn tracked_mimes(&self, target: SelectionTarget) -> Option<&[String]> {
        self.slot(target).mimes.as_deref()
    }

    /// Returns `true` if `target`'s current tracked Wayland selection has already been advertised
    /// while keyboard focus belonged to XWayland.
    #[must_use]
    pub const fn is_advertised_while_xwayland_focused(&self, target: SelectionTarget) -> bool {
        self.slot(target).advertised_while_xwayland_focused
    }

    /// Returns all `(SelectionTarget, Vec<String>)` pairs that must be re-advertised to XWayland
    /// when keyboard focus enters an XWayland surface.
    #[must_use]
    pub fn pending_readvertisements(
        &self,
        x11_owns_clipboard: bool,
        x11_owns_primary: bool,
    ) -> Vec<(SelectionTarget, Vec<String>)> {
        let mut out = Vec::new();
        for (target, x11_owns) in [
            (SelectionTarget::Clipboard, x11_owns_clipboard),
            (SelectionTarget::Primary, x11_owns_primary),
        ] {
            if x11_owns {
                continue;
            }
            let slot = self.slot(target);
            if slot.advertised_while_xwayland_focused {
                continue;
            }
            if let Some(ref mimes) = slot.mimes
                && !mimes.is_empty()
            {
                out.push((target, mimes.clone()));
            }
        }
        out
    }

    /// Marks `target` as having been successfully advertised to XWayland while XWayland holds
    /// keyboard focus.
    pub fn mark_advertised_while_xwayland_focused(&mut self, target: SelectionTarget) {
        let slot = self.slot_mut(target);
        if slot.mimes.is_some() {
            slot.advertised_while_xwayland_focused = true;
        }
    }
}

/// Bounded exponential-backoff and sliding-window circuit-breaker policy governing automatic
/// `Xwayland` crash recovery in [`XWaylandSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XWaylandRestartPolicy {
    /// Backoff delay before the first restart attempt (`500ms` by default).
    pub initial_backoff: Duration,
    /// Upper bound on exponential restart backoff (`8s` by default).
    pub max_backoff: Duration,
    /// Continuous healthy runtime required after readiness before the consecutive failure streak
    /// resets (`30s` by default).
    pub healthy_reset_window: Duration,
    /// Maximum restarts allowed within [`Self::crash_window`] before the circuit breaker opens
    /// (`5` by default). Set to `0` to disable circuit-breaker tripping.
    pub max_restarts_in_window: usize,
    /// Sliding time window used to count recent restarts for circuit-breaker tripping (`60s` by
    /// default).
    pub crash_window: Duration,
}

impl Default for XWaylandRestartPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(8),
            healthy_reset_window: Duration::from_secs(30),
            max_restarts_in_window: 5,
            crash_window: Duration::from_secs(60),
        }
    }
}

impl XWaylandRestartPolicy {
    /// Computes the bounded exponential backoff delay for 1-based restart `attempt`.
    ///
    /// With default settings this produces `500ms`, `1s`, `2s`, `4s`, `8s`, `8s`, ...
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(30);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

/// Live lifecycle status tracked by [`XWaylandSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandSupervisorStatus {
    /// `Xwayland` was spawned and is awaiting `XWaylandEvent::Ready` / `X11Wm` startup.
    Starting,
    /// `Xwayland` and [`X11Wm`] are active and serving X11 clients.
    Running,
    /// Previous `Xwayland` instance exited unexpectedly; waiting until `restart_at` to respawn.
    BackoffPending {
        /// 1-based consecutive failure attempt number for the current backoff streak.
        attempt: u32,
        /// Monotonic timestamp when the respawn becomes due.
        restart_at: Instant,
    },
    /// Crash-loop circuit breaker opened after reaching the sliding-window restart cap;
    /// automatic respawns are halted.
    CircuitOpen {
        /// Number of restarts already recorded within [`XWaylandRestartPolicy::crash_window`].
        restarts_in_window: usize,
    },
    /// Intentional compositor shutdown is in progress; automatic restarts are permanently
    /// suppressed.
    Shutdown,
}

/// Outcome returned by [`XWaylandSupervisor::record_failure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandRestartDecision {
    /// A respawn has been scheduled after the computed exponential `backoff`.
    Scheduled {
        /// 1-based consecutive failure attempt number for the current backoff streak.
        attempt: u32,
        /// Backoff delay before respawning `Xwayland`.
        backoff: Duration,
        /// Monotonic timestamp when the respawn becomes due.
        restart_at: Instant,
    },
    /// The sliding-window restart cap has been reached and automatic restarts are halted.
    CircuitOpened {
        /// Number of restarts already recorded within [`XWaylandRestartPolicy::crash_window`].
        restarts_in_window: usize,
    },
    /// Restart scheduling was suppressed because [`XWaylandSupervisor::shutdown`] was called.
    Suppressed,
}

/// Clock-injected bounded crash-recovery state machine for [`XWaylandHost`].
#[derive(Debug, Clone)]
pub struct XWaylandSupervisor {
    policy: XWaylandRestartPolicy,
    status: XWaylandSupervisorStatus,
    ready_at: Option<Instant>,
    consecutive_failures: u32,
    recent_restarts: VecDeque<Instant>,
    restart_count: u32,
    shutting_down: bool,
}

impl Default for XWaylandSupervisor {
    fn default() -> Self {
        Self::new(XWaylandRestartPolicy::default())
    }
}

impl XWaylandSupervisor {
    /// Creates a new [`XWaylandSupervisor`] in [`XWaylandSupervisorStatus::Starting`] with the
    /// given `policy`.
    #[must_use]
    pub fn new(policy: XWaylandRestartPolicy) -> Self {
        Self {
            policy,
            status: XWaylandSupervisorStatus::Starting,
            ready_at: None,
            consecutive_failures: 0,
            recent_restarts: VecDeque::new(),
            restart_count: 0,
            shutting_down: false,
        }
    }

    /// Returns the active [`XWaylandRestartPolicy`].
    #[must_use]
    pub const fn policy(&self) -> XWaylandRestartPolicy {
        self.policy
    }

    /// Returns the current [`XWaylandSupervisorStatus`].
    #[must_use]
    pub const fn status(&self) -> XWaylandSupervisorStatus {
        self.status
    }

    /// Returns `true` once [`Self::shutdown`] has been called.
    #[must_use]
    pub const fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    /// Returns the cumulative number of `Xwayland` respawns recorded by this supervisor.
    #[must_use]
    pub const fn restart_count(&self) -> u32 {
        self.restart_count
    }

    /// Marks the currently spawned `Xwayland` instance as ready and serving [`X11Wm`] at `now`.
    pub fn note_ready(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = Some(now);
        self.status = XWaylandSupervisorStatus::Running;
    }

    /// Updates healthy-uptime bookkeeping while `Xwayland` is running, resetting the consecutive
    /// failure streak once continuous uptime reaches
    /// [`XWaylandRestartPolicy::healthy_reset_window`].
    pub fn note_healthy_tick(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        if let Some(ready_at) = self.ready_at
            && now.saturating_duration_since(ready_at) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }
    }

    /// Records an unexpected `Xwayland` startup error, X11WM disconnect, or failed respawn at
    /// `now` and decides whether to schedule a backed-off restart or open the circuit breaker.
    pub fn record_failure(&mut self, now: Instant) -> XWaylandRestartDecision {
        if self.shutting_down {
            self.status = XWaylandSupervisorStatus::Shutdown;
            return XWaylandRestartDecision::Suppressed;
        }

        if let XWaylandSupervisorStatus::CircuitOpen { restarts_in_window } = self.status {
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }

        if let Some(ready_at) = self.ready_at.take()
            && now.saturating_duration_since(ready_at) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }

        while let Some(&oldest) = self.recent_restarts.front() {
            if now.saturating_duration_since(oldest) >= self.policy.crash_window {
                let _ = self.recent_restarts.pop_front();
            } else {
                break;
            }
        }

        let restarts_in_window = self.recent_restarts.len();
        if self.policy.max_restarts_in_window > 0
            && restarts_in_window >= self.policy.max_restarts_in_window
        {
            self.status = XWaylandSupervisorStatus::CircuitOpen { restarts_in_window };
            warn!(
                restarts_in_window,
                window_secs = self.policy.crash_window.as_secs(),
                "XWayland crash-loop circuit breaker opened; automatic restarts halted"
            );
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }

        self.recent_restarts.push_back(now);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let attempt = self.consecutive_failures;
        let backoff = self.policy.backoff_for_attempt(attempt);
        let restart_at = now.checked_add(backoff).unwrap_or(now);
        self.status = XWaylandSupervisorStatus::BackoffPending {
            attempt,
            restart_at,
        };
        info!(
            attempt,
            backoff_ms = backoff.as_millis(),
            restarts_in_window = self.recent_restarts.len(),
            "scheduled supervised XWayland restart"
        );
        XWaylandRestartDecision::Scheduled {
            attempt,
            backoff,
            restart_at,
        }
    }

    /// Returns `true` when a scheduled restart backoff timer has elapsed at `now`.
    #[must_use]
    pub fn is_restart_due(&self, now: Instant) -> bool {
        if self.shutting_down {
            return false;
        }
        matches!(
            self.status,
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } if now >= restart_at
        )
    }

    /// Marks that a replacement `Xwayland` instance has been spawned and is awaiting readiness.
    pub fn note_respawned(&mut self, _now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = None;
        self.restart_count = self.restart_count.saturating_add(1);
        self.status = XWaylandSupervisorStatus::Starting;
    }

    /// Returns the remaining duration until the next scheduled restart wakeup, or `None` when no
    /// backoff timer is pending.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        if self.shutting_down {
            return None;
        }
        match self.status {
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } => {
                Some(restart_at.saturating_duration_since(now))
            }
            _ => None,
        }
    }

    /// Marks the supervisor as shutting down, canceling any pending backoff timer and suppressing
    /// all future restarts.
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.ready_at = None;
        self.status = XWaylandSupervisorStatus::Shutdown;
    }
}

/// Hosts the `Xwayland` child process, its Smithay [`X11Wm`], and bounded crash-recovery
/// supervision on a dedicated `calloop` event loop whose readiness fd can be embedded cleanly
/// into both `drm` (`epoll_wait`) and `nested` (`winit`) backends.
pub struct XWaylandHost {
    event_loop: EventLoop<'static, KylverState>,
    source_token: Option<RegistrationToken>,
    supervisor: XWaylandSupervisor,
}

impl XWaylandHost {
    /// Spawns `Xwayland` with the default [`XWaylandRestartPolicy`] and registers its readiness
    /// handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start(state: &mut KylverState) -> anyhow::Result<Self> {
        Self::start_with_policy(state, XWaylandRestartPolicy::default())
    }

    /// Spawns `Xwayland` with an explicit [`XWaylandRestartPolicy`] and registers its readiness
    /// handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start_with_policy(
        state: &mut KylverState,
        policy: XWaylandRestartPolicy,
    ) -> anyhow::Result<Self> {
        let event_loop: EventLoop<'static, KylverState> =
            EventLoop::try_new().context("failed to create XWayland calloop EventLoop")?;
        state.xwayland_loop_handle = Some(event_loop.handle());
        state.xwayland_needs_restart = false;

        let token = spawn_xwayland_source(&event_loop, state)?;

        Ok(Self {
            event_loop,
            source_token: Some(token),
            supervisor: XWaylandSupervisor::new(policy),
        })
    }

    /// Clones the underlying `epoll` file descriptor for zero-CPU readiness polling in `drm.rs`.
    ///
    /// # Errors
    /// Returns an error if duplicating the poll fd fails.
    pub fn poll_fd(&self) -> anyhow::Result<OwnedFd> {
        self.event_loop
            .as_fd()
            .try_clone_to_owned()
            .context("failed to clone XWayland calloop poll fd")
    }

    /// Returns a read-only view of the bounded [`XWaylandSupervisor`] state machine.
    #[must_use]
    pub const fn supervisor(&self) -> &XWaylandSupervisor {
        &self.supervisor
    }

    /// Returns the remaining duration until the next scheduled XWayland restart attempt, or `None`
    /// when no restart backoff is pending.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.supervisor.next_wakeup(now)
    }

    /// Marks the XWayland host as shutting down so intentional teardown never schedules a restart,
    /// and detaches the active XWayland event source.
    pub fn shutdown(&mut self, state: &mut KylverState) {
        self.supervisor.shutdown();
        state.xwayland_needs_restart = false;
        if let Some(token) = self.source_token.take() {
            self.event_loop.handle().remove(token);
        }
        let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
        state.xwayland_needs_restart = false;
    }

    /// Drains all pending XWayland / X11WM events without blocking and drives bounded crash
    /// recovery whenever a scheduled restart becomes due.
    pub fn dispatch(&mut self, state: &mut KylverState) {
        if let Err(err) = self.event_loop.dispatch(Some(Duration::ZERO), state) {
            warn!(error = %err, "XWayland event loop dispatch error");
        }

        if self.supervisor.is_shutting_down() {
            state.xwayland_needs_restart = false;
            return;
        }

        let now = Instant::now();

        if state.xwm.is_some() && !state.xwayland_needs_restart {
            match self.supervisor.status() {
                XWaylandSupervisorStatus::Starting => self.supervisor.note_ready(now),
                XWaylandSupervisorStatus::Running => self.supervisor.note_healthy_tick(now),
                XWaylandSupervisorStatus::BackoffPending { .. }
                | XWaylandSupervisorStatus::CircuitOpen { .. }
                | XWaylandSupervisorStatus::Shutdown => {}
            }
        }

        let needs_restart = std::mem::take(&mut state.xwayland_needs_restart);
        if needs_restart
            && matches!(
                self.supervisor.status(),
                XWaylandSupervisorStatus::Starting | XWaylandSupervisorStatus::Running
            )
        {
            self.detach_active_source(state);
            let _ = self.supervisor.record_failure(now);
        }

        if self.supervisor.is_restart_due(now) {
            self.detach_active_source(state);
            match spawn_xwayland_source(&self.event_loop, state) {
                Ok(token) => {
                    self.source_token = Some(token);
                    self.supervisor.note_respawned(now);
                    state.xwayland_restart_count = state.xwayland_restart_count.saturating_add(1);
                    state.push_shell_state_snapshot();
                    info!(
                        restart_count = state.xwayland_restart_count,
                        "respawned XWayland server"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "failed to respawn XWayland server");
                    let _ = self.supervisor.record_failure(now);
                }
            }
        }
    }

    fn detach_active_source(&mut self, state: &mut KylverState) {
        if let Some(token) = self.source_token.take() {
            self.event_loop.handle().remove(token);
            let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
            state.xwayland_needs_restart = false;
        }
    }
}

fn apply_scaled_x11_cursor(wm: &mut X11Wm, scale_120: u32, theme: &str, size: u32) {
    let mut cursor_cache = CursorThemeCache::from_env();
    let _ = cursor_cache.reload(theme.to_owned(), size);
    let default_cursor =
        cursor_cache.get_for_scale(smithay::input::pointer::CursorIcon::Default, scale_120);
    let cw = u16::try_from(default_cursor.width).unwrap_or(24);
    let ch = u16::try_from(default_cursor.height).unwrap_or(24);
    let hx = u16::try_from(default_cursor.hotspot_x.max(0)).unwrap_or(0);
    let hy = u16::try_from(default_cursor.hotspot_y.max(0)).unwrap_or(0);
    if let Err(err) = wm.set_cursor(
        &default_cursor.argb8888_premul,
        (cw, ch).into(),
        (hx, hy).into(),
    ) {
        debug!(error = %err, "failed to set scaled XWayland root cursor");
    }
}

/// Maximum accepted byte length for a cursor theme identifier.
pub const MAX_CURSOR_THEME_BYTES: usize = 128;

/// Returns `true` if `theme` (after trimming surrounding whitespace) is a safe, valid XCursor
/// theme identifier: non-empty, at most [`MAX_CURSOR_THEME_BYTES`] bytes, containing no control
/// characters, `'='`, `'/'`, or `'\\'`, and not `"."` or `".."`.
#[must_use]
pub fn is_valid_cursor_theme(theme: &str) -> bool {
    let trimmed = theme.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CURSOR_THEME_BYTES
        || trimmed == "."
        || trimmed == ".."
    {
        return false;
    }
    !trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '=' | '/' | '\\'))
}

/// Sanitizes a cursor theme identifier, returning the trimmed value when valid under
/// [`is_valid_cursor_theme`] or `"default"` otherwise.
#[must_use]
pub fn sanitize_cursor_theme(theme: &str) -> &str {
    let trimmed = theme.trim();
    if is_valid_cursor_theme(trimmed) {
        trimmed
    } else {
        "default"
    }
}

/// Asynchronously updates `XCURSOR_THEME` and `XCURSOR_SIZE` in the D-Bus and `systemd --user`
/// activation environments without blocking the compositor event loop.
pub fn sync_cursor_activation_environment(theme: &str, size: u32) {
    let effective_theme = sanitize_cursor_theme(theme);
    let size_str = size.to_string();
    let mut envs = std::collections::BTreeMap::new();
    envs.insert("XCURSOR_THEME".to_owned(), effective_theme.to_owned());
    envs.insert("XCURSOR_SIZE".to_owned(), size_str.clone());

    let runner = SystemCommandRunner;
    let theme_arg = format!("XCURSOR_THEME={effective_theme}");
    let size_arg = format!("XCURSOR_SIZE={size_str}");
    if let Err(err) = runner.spawn_detached(
        "systemctl",
        &[
            "--user",
            "set-environment",
            theme_arg.as_str(),
            size_arg.as_str(),
        ],
        &std::collections::BTreeMap::new(),
    ) {
        debug!(
            theme = effective_theme,
            size,
            error = %err,
            "failed to spawn systemctl --user set-environment for cursor update"
        );
    }
    if let Err(err) = runner.spawn_detached(
        "dbus-update-activation-environment",
        &["--systemd", "XCURSOR_THEME", "XCURSOR_SIZE"],
        &envs,
    ) {
        debug!(
            theme = effective_theme,
            size,
            error = %err,
            "failed to spawn dbus-update-activation-environment for cursor update"
        );
    }
}

/// Maximum duration allowed for a best-effort `xrdb -nocpp -merge` helper before terminating it.
const XRDB_MERGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval used while waiting for `xrdb -nocpp -merge` to exit within [`XRDB_MERGE_TIMEOUT`].
const XRDB_POLL_INTERVAL: Duration = Duration::from_millis(20);

fn publish_xft_dpi_async(x_display: String, dpi: i32) {
    let payload = format!("Xft.dpi: {dpi}\n");
    if let Err(err) = std::thread::Builder::new()
        .name("kylver-xrdb".to_owned())
        .spawn(move || {
            let mut child = match crate::rlimit::command("xrdb")
                .args(["-nocpp", "-merge"])
                .env("DISPLAY", &x_display)
                .env_remove("WAYLAND_SOCKET")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(err) => {
                    debug!(error = %err, x_display = %x_display, "xrdb unavailable; skipped Xft.dpi merge");
                    return;
                }
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.as_bytes());
            }
            let deadline = Instant::now() + XRDB_MERGE_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_status)) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            warn!(
                                x_display = %x_display,
                                timeout_ms = XRDB_MERGE_TIMEOUT.as_millis(),
                                "xrdb -nocpp -merge timed out; terminating stalled child"
                            );
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        std::thread::sleep(XRDB_POLL_INTERVAL);
                    }
                    Err(err) => {
                        debug!(error = %err, x_display = %x_display, "failed polling xrdb child status");
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        })
    {
        debug!(error = %err, "failed to spawn background xrdb helper thread");
    }
}

fn target_xwayland_scale(state: &KylverState) -> f64 {
    let max_scale_120 = state
        .outputs
        .iter()
        .filter(|out| out.is_independent())
        .map(|out| out.info.scale_120.max(60))
        .max()
        .unwrap_or(120);
    compute_xwayland_scale(max_scale_120, state.xwayland_scale_mode)
}

fn target_xwayland_client_scale(state: &KylverState) -> f64 {
    if state.xwayland_uses_per_output_native_space() {
        1.0
    } else {
        target_xwayland_scale(state)
    }
}

fn target_xwayland_dpi_scale(state: &KylverState) -> f64 {
    if state.xwayland_uses_per_output_native_space() {
        state
            .primary_output()
            .map(|out| (f64::from(out.info.scale_120.max(120)) / 120.0).clamp(1.0, 4.0))
            .unwrap_or_else(|| target_xwayland_scale(state))
    } else {
        target_xwayland_scale(state)
    }
}

fn x11_surface_bounds(surface: &X11Surface) -> Rect {
    let geo = surface.geometry();
    Rect::new(
        geo.loc.x as f32,
        geo.loc.y as f32,
        geo.size.w.max(1) as f32,
        geo.size.h.max(1) as f32,
    )
}

fn spawn_xwayland_source(
    event_loop: &EventLoop<'static, KylverState>,
    state: &KylverState,
) -> anyhow::Result<RegistrationToken> {
    let loop_handle = event_loop.handle();
    let wm_handle = event_loop.handle();

    let (xcursor_theme, cursor_size_px) = state.effective_cursor_config();
    let xcursor_size = cursor_size_px.to_string();
    let (xwayland, client) = XWayland::spawn(
        &state.display_handle,
        None,
        [
            ("XCURSOR_SIZE", xcursor_size.as_str()),
            ("XCURSOR_THEME", xcursor_theme.as_str()),
        ],
        true,
        Stdio::null(),
        Stdio::null(),
        |_| (),
    )
    .context("failed to spawn Xwayland (is xorg-xwayland installed?)")?;

    let initial_scale = target_xwayland_client_scale(state);
    if let Some(data) = client.get_data::<XWaylandClientData>() {
        data.compositor_state.set_client_scale(initial_scale);
    }

    let xwayland_client = client.clone();
    let token = loop_handle
        .insert_source(xwayland, move |event, (), state| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                let display_str = format!(":{display_number}");
                match X11Wm::start_wm(wm_handle.clone(), x11_socket, xwayland_client.clone()) {
                    Ok(wm) => {
                        state.xwm = Some(wm);
                        state.xwayland_display = Some(display_str.clone());
                        state.xwayland_client = Some(xwayland_client.clone());
                        state.xwayland_needs_restart = false;
                        state.last_xwayland_xft_dpi = None;
                        state.sync_xwayland_scale();
                        state.push_shell_state_snapshot();
                        if !state.headless_mode {
                            SessionEnvSync::new().publish_xwayland_display(&display_str);
                        }
                        info!(
                            display = %display_str,
                            "XWayland ready (Steam and X11 apps enabled)"
                        );
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to start Smithay X11Wm");
                        state.xwm = None;
                        state.xwayland_display = None;
                        state.xwayland_client = None;
                        state.last_xwayland_xft_dpi = None;
                        state.xwayland_needs_restart = true;
                        state.push_shell_state_snapshot();
                    }
                }
            }
            XWaylandEvent::Error => {
                warn!("XWayland server exited unexpectedly during startup");
                state.xwm = None;
                state.xwayland_display = None;
                state.xwayland_client = None;
                state.last_xwayland_xft_dpi = None;
                state.xwayland_needs_restart = true;
                state.push_shell_state_snapshot();
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to insert XWayland event source: {err}"))?;

    Ok(token)
}

impl XWaylandShellHandler for KylverState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        if let Some(&win_id) = self.x11_to_window.get(&surface.window_id()) {
            self.surface_to_window.insert(wl_surface.id(), win_id);
            self.sync_window_output_membership(win_id);
            if !self.core.is_locked() && self.core.focused_window() == Some(win_id) {
                if let Some(xwm) = self.xwm.as_mut() {
                    let _ = xwm.raise_window(&surface);
                }
                if self.shell.exclusive_keyboard_surface().is_none() {
                    let keyboard = self.keyboard.clone();
                    if keyboard.is_grabbed() {
                        keyboard.unset_grab(self);
                    }
                    // Force a fresh `X11Surface::enter` now that `wl_surface` is bound so both X11
                    // `SetInputFocus` / `WM_TAKE_FOCUS` and Wayland `wl_keyboard::enter` are sent.
                    let s1 = SERIAL_COUNTER.next_serial();
                    keyboard.set_focus(self, None, s1);
                    let s2 = SERIAL_COUNTER.next_serial();
                    keyboard.set_focus(self, Some(FocusTarget::X11(surface)), s2);
                }
            }
        } else if surface.is_override_redirect() {
            let bounds = self.x11_surface_logical_rect(&surface);
            self.update_surface_outputs(&wl_surface, bounds);
        }
        self.needs_redraw = true;
    }
}

impl XWaylandKeyboardGrabHandler for KylverState {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        if self.core.is_locked() {
            return None;
        }
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(ManagedWindow::X11(x11)) = self.windows.get(&win_id)
        {
            return Some(FocusTarget::X11(x11.clone()));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            return Some(FocusTarget::X11(or_win.clone()));
        }
        Some(FocusTarget::Wayland(surface.clone()))
    }
}

impl XwmHandler for KylverState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("X11Wm active during XwmHandler callback")
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(x11_id = window.window_id(), "new X11 window created");
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(
            x11_id = window.window_id(),
            "new X11 override-redirect window created"
        );
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(err) = window.set_mapped(true) {
            warn!(
                x11_id = window.window_id(),
                error = %err,
                "failed to map X11 window"
            );
            return;
        }
        self.register_managed_x11_window(window);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            let bounds = self.x11_surface_logical_rect(&window);
            self.update_surface_outputs(&wl, bounds);
        }
        if !self
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == x11_id)
        {
            self.override_redirect_windows.push(window);
        }
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.needs_redraw = true;
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.remove_x11_window(&window);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.remove_x11_window(&window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let current = window.geometry();
        let req_x = x.unwrap_or(current.loc.x);
        let req_y = y.unwrap_or(current.loc.y);
        let req_w = w
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(current.size.w)
            .max(1);
        let req_h = h
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(current.size.h)
            .max(1);

        let req_raw = Rectangle::new((req_x, req_y).into(), (req_w, req_h).into());

        if window.is_override_redirect() {
            let _ = window.configure(req_raw);
            if let Some(wl) = window.wl_surface() {
                let bounds = self.x11_rect_to_logical(req_raw, None);
                self.update_surface_outputs(&wl, bounds);
            }
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
            self.needs_redraw = true;
            return;
        }

        if let Some(&win_id) = self.x11_to_window.get(&window.window_id()) {
            let preferred_output = self.core.output_for_window(win_id);
            let allow_client_rect = self.core.is_floating_layout()
                || self.core.window(win_id).is_some_and(|w| w.floating);
            if allow_client_rect {
                let req_logical = self.x11_rect_to_logical(req_raw, preferred_output);
                let insets = crate::ssd_input::floating_window_ssd_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let usable = self.usable_rect_for_window(win_id);
                let max_w = usable.width.max(1.0);
                let max_h = usable.height.max(1.0);
                let outer_w = (req_logical.width + insets.left + insets.right).min(max_w);
                let outer_h = (req_logical.height + insets.top + insets.bottom).min(max_h);
                let outer_x = (req_logical.x - insets.left)
                    .clamp(usable.x, (usable.x + max_w - outer_w).max(usable.x));
                let outer_y = (req_logical.y - insets.top)
                    .clamp(usable.y, (usable.y + max_h - outer_h).max(usable.y));
                let outer_rect = Rect::new(outer_x, outer_y, outer_w, outer_h);
                self.dispatch(Action::SetFloatingRect {
                    id: win_id,
                    rect: outer_rect,
                });
                let content_rect = insets.content_rect(outer_rect);
                let content_w = (content_rect.width.round() as i32).max(1);
                let content_h = (content_rect.height.round() as i32).max(1);
                self.dispatch(Action::WindowCommittedSize {
                    id: win_id,
                    size: kylver_core::Size::new(content_w, content_h),
                });
                let x11_rect = self.logical_rect_to_x11(
                    content_rect,
                    self.core.output_for_window(win_id).or(preferred_output),
                );
                let _ = window.configure(x11_rect);
            } else if let Some(pose) = self.core.window(win_id).map(|w| w.desired_pose.clone()) {
                // Keep compositor's authoritative tiled content geometry so menus align properly.
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_rect = insets.content_rect(pose.rect);
                let rect = self.logical_rect_to_x11(content_rect, preferred_output);
                let _ = window.configure(rect);
            }
        } else {
            let _ = window.configure(req_raw);
        }
        self.needs_redraw = true;
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if window.is_override_redirect()
            && let Some(wl) = window.wl_surface()
        {
            let bounds = self.x11_rect_to_logical(geometry, None);
            self.update_surface_outputs(&wl, bounds);
        }
        self.needs_redraw = true;
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            let _ = self.sync_window_metadata(win_id);
        } else if matches!(property, WmWindowProperty::NormalHints)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            let _ = self.sync_window_size_hints(win_id);
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
        } else {
            let _ = window.set_maximized(true);
            self.sync_x11_geometries();
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: false,
            });
        } else {
            let _ = window.set_maximized(false);
            self.sync_x11_geometries();
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(true);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(false);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: false,
            });
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        resize_edge: ResizeEdge,
    ) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            let edges = match resize_edge {
                ResizeEdge::Top => ResizeEdges::TOP,
                ResizeEdge::Bottom => ResizeEdges::BOTTOM,
                ResizeEdge::Left => ResizeEdges::LEFT,
                ResizeEdge::Right => ResizeEdges::RIGHT,
                ResizeEdge::TopLeft => ResizeEdges::TOP_LEFT,
                ResizeEdge::TopRight => ResizeEdges::TOP_RIGHT,
                ResizeEdge::BottomLeft => ResizeEdges::BOTTOM_LEFT,
                ResizeEdge::BottomRight => ResizeEdges::BOTTOM_RIGHT,
            };
            self.dispatch(Action::BeginResize {
                window: id,
                pointer,
                edges: Some(edges),
            });
        }
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            self.dispatch(Action::BeginMove {
                window: id,
                pointer,
            });
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        self.is_keyboard_focused_on_xwayland()
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if self.core.is_locked() {
            debug!(
                ?selection,
                "blocked X11 selection read while session is locked"
            );
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                self.forward_wayland_clipboard_to_x11(mime_type, fd);
            }
            SelectionTarget::Primary => {
                if let Some(owner) = self.primary_selection_owner_client.clone() {
                    self.thaw_frozen_windows_for_client(&owner);
                }
                if let Err(err) = request_primary_client_selection(&self.seat, mime_type, fd) {
                    debug!(?selection, error = %err, "failed to forward Wayland primary selection to X11");
                }
            }
        }
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if self.core.is_locked() {
            debug!(
                ?selection,
                "ignored X11 selection update while session is locked"
            );
            return;
        }
        self.xwayland_selection_bridge
            .record_x11_selection(selection);
        match selection {
            SelectionTarget::Clipboard => {
                self.clipboard_owner_client = None;
                self.clipboard_owner_source = None;
                self.clipboard_persistence.on_external_selection_taken_over(
                    crate::data_control::offers_sensitive_mime(&mime_types),
                );
                set_data_device_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    SelectionOrigin::XWayland(xwm),
                );
            }
            SelectionTarget::Primary => {
                self.primary_selection_owner_client = None;
                self.primary_selection_owner_source = None;
                self.clipboard_persistence
                    .on_external_primary_selection_taken_over();
                set_primary_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    SelectionOrigin::XWayland(xwm),
                );
            }
        }
        self.reevaluate_stashed_windows();
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                let owns = current_data_device_selection_userdata(&self.seat)
                    .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm));
                if owns {
                    self.clipboard_owner_client = None;
                    self.clipboard_owner_source = None;
                    clear_data_device_selection(&self.display_handle, &self.seat);
                    self.clipboard_persistence.on_external_selection_cleared();
                    self.xwayland_selection_bridge
                        .clear_selection(SelectionTarget::Clipboard);
                    self.reevaluate_stashed_windows();
                }
            }
            SelectionTarget::Primary => {
                let owns = current_primary_selection_userdata(&self.seat)
                    .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm));
                if owns {
                    self.primary_selection_owner_client = None;
                    self.primary_selection_owner_source = None;
                    clear_primary_selection(&self.display_handle, &self.seat);
                    self.xwayland_selection_bridge
                        .clear_selection(SelectionTarget::Primary);
                    self.reevaluate_stashed_windows();
                }
            }
        }
    }

    fn disconnected(&mut self, xwm: XwmId) {
        warn!("X11Wm disconnected from XWayland");
        if current_data_device_selection_userdata(&self.seat)
            .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm))
        {
            clear_data_device_selection(&self.display_handle, &self.seat);
            self.clipboard_persistence.on_external_selection_cleared();
            self.xwayland_selection_bridge
                .clear_selection(SelectionTarget::Clipboard);
        }
        if current_primary_selection_userdata(&self.seat)
            .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm))
        {
            clear_primary_selection(&self.display_handle, &self.seat);
            self.xwayland_selection_bridge
                .clear_selection(SelectionTarget::Primary);
        }
        self.xwayland_selection_bridge.on_xwayland_disconnected();
        self.xwm = None;
        self.xwayland_display = None;
        self.xwayland_client = None;
        self.last_xwayland_xft_dpi = None;
        self.xwayland_needs_restart = true;
        self.push_shell_state_snapshot();
        self.override_redirect_windows.clear();
        let x11_ids: Vec<WindowId> = self.x11_to_window.values().copied().collect();
        self.x11_to_window.clear();
        for id in x11_ids {
            self.stash.resume_window(id);
            self.recent_overview_close_requests.remove(&id);
            self.modal_windows.remove(&id);
            self.foreign_toplevels
                .remove(&mut self.foreign_toplevel_list, id);
            if let Some(win) = self.windows.remove(&id)
                && let Some(wl) = win.wl_surface()
            {
                self.surface_to_window.remove(&wl.id());
            }
            self.dispatch(Action::WindowRemoved { id });
        }
    }
}

impl KylverState {
    /// Forwards the active Wayland clipboard selection into an XWayland `send_selection` pipe,
    /// serving [`SelectionOrigin::CompositorPersisted`] payloads directly from
    /// [`Self::clipboard_persistence`] and falling back to [`request_data_device_client_selection`]
    /// for live Wayland client selections. Blocked unconditionally while the session is locked.
    pub(crate) fn forward_wayland_clipboard_to_x11(&mut self, mime_type: String, fd: OwnedFd) {
        if self.core.is_locked() {
            debug!(%mime_type, "blocked X11 clipboard read while session is locked");
            return;
        }
        let persisted_gen =
            current_data_device_selection_userdata(&self.seat).and_then(|ud| match *ud {
                SelectionOrigin::CompositorPersisted(generation) => Some(generation),
                SelectionOrigin::XWayland(_) => None,
            });
        if let Some(generation) = persisted_gen {
            self.on_send_persisted_selection(generation, &mime_type, fd);
        } else {
            if let Some(owner) = self.clipboard_owner_client.clone() {
                self.thaw_frozen_windows_for_client(&owner);
            }
            if let Err(err) = request_data_device_client_selection(&self.seat, mime_type, fd) {
                debug!(
                    selection = ?SelectionTarget::Clipboard,
                    error = %err,
                    "failed to forward Wayland clipboard to X11"
                );
            }
        }
    }

    /// Returns `true` when `focused` resolves to a `wl_surface` owned by the live `Xwayland`
    /// client (covering both managed X11 windows and X11 override-redirect surfaces).
    #[must_use]
    pub(crate) fn focus_belongs_to_xwayland(&self, focused: Option<&FocusTarget>) -> bool {
        let Some(ref xwayland_client) = self.xwayland_client else {
            return false;
        };
        let Some(focused) = focused else {
            return false;
        };
        let Some(wl) = focused.wl_surface() else {
            return false;
        };
        self.display_handle
            .get_client(wl.id())
            .ok()
            .is_some_and(|client| client == *xwayland_client)
    }

    /// Returns `true` when the primary seat's current keyboard focus belongs to the live
    /// `Xwayland` client.
    #[must_use]
    pub(crate) fn is_keyboard_focused_on_xwayland(&self) -> bool {
        let focused = self.keyboard.current_focus();
        self.focus_belongs_to_xwayland(focused.as_ref())
    }

    /// Computes any Wayland/compositor-persisted clipboard or primary selections that must be
    /// re-advertised to XWayland when keyboard focus transitions to `focused`.
    #[must_use]
    pub(crate) fn collect_xwayland_selection_readvertisements(
        &mut self,
        focused: Option<&FocusTarget>,
    ) -> Vec<(SelectionTarget, Vec<String>)> {
        if self.core.is_locked() || !self.focus_belongs_to_xwayland(focused) {
            return Vec::new();
        }
        let x11_owns_clipboard = current_data_device_selection_userdata(&self.seat)
            .is_some_and(|ud| matches!(*ud, SelectionOrigin::XWayland(_)));
        if x11_owns_clipboard {
            self.xwayland_selection_bridge
                .record_x11_selection(SelectionTarget::Clipboard);
        }
        let x11_owns_primary = current_primary_selection_userdata(&self.seat)
            .is_some_and(|ud| matches!(*ud, SelectionOrigin::XWayland(_)));
        if x11_owns_primary {
            self.xwayland_selection_bridge
                .record_x11_selection(SelectionTarget::Primary);
        }
        self.xwayland_selection_bridge
            .pending_readvertisements(x11_owns_clipboard, x11_owns_primary)
    }

    /// Re-advertises pending non-X11 clipboard and primary selections to `X11Wm::new_selection`
    /// when keyboard focus enters an XWayland surface so X11 clients that eagerly import on
    /// `XFixesSelectionNotify` (such as Wine/Proton and WPS Office) can read while
    /// `allow_selection_access` permits access.
    pub(crate) fn sync_xwayland_selections_on_focus_change(
        &mut self,
        focused: Option<&FocusTarget>,
    ) {
        let pending = self.collect_xwayland_selection_readvertisements(focused);
        if pending.is_empty() {
            return;
        }
        for (target, mimes) in pending {
            if let Some(xwm) = self.xwm.as_mut() {
                match xwm.new_selection(target, Some(mimes)) {
                    Ok(()) => {
                        self.xwayland_selection_bridge
                            .mark_advertised_while_xwayland_focused(target);
                    }
                    Err(err) => {
                        debug!(
                            ?target,
                            error = %err,
                            "failed to re-advertise Wayland selection to X11 on focus change"
                        );
                    }
                }
            } else {
                #[cfg(test)]
                if self.test_record_xwm_readvertisements {
                    self.test_xwm_selection_readvertisements
                        .push((target, mimes));
                    self.xwayland_selection_bridge
                        .mark_advertised_while_xwayland_focused(target);
                }
            }
        }
    }

    /// Returns `true` when [`Self::xwayland_scale_mode`] uses per-output native physical geometry
    /// via [`XWaylandOutputSpace`].
    #[must_use]
    pub const fn xwayland_uses_per_output_native_space(&self) -> bool {
        self.xwayland_scale_mode.uses_per_output_native_space()
    }

    /// Returns `true` when `client` is the XWayland Wayland client (matched either via Smithay's
    /// [`XWaylandClientData`] attachment or via [`Self::xwayland_client`]).
    #[must_use]
    pub fn is_xwayland_client(&self, client: &Client) -> bool {
        client.get_data::<XWaylandClientData>().is_some()
            || self.xwayland_client.as_ref().is_some_and(|xw| xw == client)
    }

    /// Returns the active per-output XWayland physical pixel coordinate space.
    #[must_use]
    pub const fn xwayland_output_space(&self) -> &XWaylandOutputSpace {
        &self.xwayland_output_space
    }

    /// Returns the `(scale_x, scale_y)` X11-pixels-per-logical-unit factors for `output_id` in
    /// per-output native mode (or `(1.0, 1.0)` when unavailable or in uniform mode).
    #[must_use]
    pub fn xwayland_scale_for_output(&self, output_id: OutputId) -> (f64, f64) {
        if !self.xwayland_uses_per_output_native_space() {
            return (1.0, 1.0);
        }
        self.xwayland_output_space
            .entry_for_output(output_id)
            .or_else(|| self.xwayland_output_space.entries().first())
            .map_or((1.0, 1.0), |e| (e.scale_x, e.scale_y))
    }

    /// Returns the `(scale_x, scale_y)` X11-pixels-per-logical-unit factors for managed window
    /// `win_id` in per-output native mode.
    #[must_use]
    pub fn xwayland_scale_for_window(&self, win_id: WindowId) -> (f64, f64) {
        if !self.xwayland_uses_per_output_native_space() {
            return (1.0, 1.0);
        }
        let oid = self
            .core
            .output_for_window(win_id)
            .or_else(|| self.primary_output().map(|o| o.id));
        oid.map_or((1.0, 1.0), |id| self.xwayland_scale_for_output(id))
    }

    /// Returns the `(scale_x, scale_y)` X11-pixels-per-logical-unit factors for an `X11Surface`
    /// (managed or override-redirect) in per-output native mode.
    #[must_use]
    pub fn xwayland_scale_for_x11_surface(&self, surface: &X11Surface) -> (f64, f64) {
        if !self.xwayland_uses_per_output_native_space() {
            return (1.0, 1.0);
        }
        if let Some(&win_id) = self.x11_to_window.get(&surface.window_id()) {
            return self.xwayland_scale_for_window(win_id);
        }
        self.xwayland_output_space
            .entry_for_x11_rect(surface.geometry())
            .or_else(|| {
                self.primary_output()
                    .and_then(|o| self.xwayland_output_space.entry_for_output(o.id))
            })
            .or_else(|| self.xwayland_output_space.entries().first())
            .map_or((1.0, 1.0), |e| (e.scale_x, e.scale_y))
    }

    /// Returns `Some((scale_x, scale_y))` when `surface` belongs to an XWayland managed or
    /// override-redirect window under per-output native XWayland scaling so rendering and
    /// committed-size tracking divide its raw X11 pixel buffer size into logical compositor units.
    #[must_use]
    pub fn xwayland_surface_scale(&self, surface: &WlSurface) -> Option<(f64, f64)> {
        if !self.xwayland_uses_per_output_native_space() {
            return None;
        }
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && (matches!(self.windows.get(&win_id), Some(ManagedWindow::X11(_)))
                || surface
                    .client()
                    .as_ref()
                    .is_some_and(|c| self.is_xwayland_client(c)))
        {
            return Some(self.xwayland_scale_for_window(win_id));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            return Some(self.xwayland_scale_for_x11_surface(or_win));
        }
        None
    }

    /// Returns `Some((scale_x, scale_y))` when pointer/touch coordinates delivered to `surface`
    /// must be multiplied from compositor logical units into X11 pixel coordinates.
    #[must_use]
    pub fn xwayland_pointer_scale_for_x11(&self, surface: &X11Surface) -> Option<(f64, f64)> {
        if !self.xwayland_uses_per_output_native_space() {
            return None;
        }
        Some(self.xwayland_scale_for_x11_surface(surface))
    }

    /// Converts a compositor logical rectangle into the `Rectangle<i32, Logical>` passed to
    /// [`X11Surface::configure`].
    ///
    /// Under [`XWaylandScaleMode::Native`], maps through [`Self::xwayland_output_space`] into
    /// exact per-output X11 physical pixel coordinates (with Smithay's `client_scale == 1.0`).
    /// Under uniform modes (`Auto`, `Unscaled`), passes rounded logical coordinates directly so
    /// Smithay's `client_scale` performs the uniform scaling.
    #[must_use]
    pub fn logical_rect_to_x11(
        &self,
        rect: Rect,
        preferred_output: Option<OutputId>,
    ) -> Rectangle<i32, Logical> {
        if self.xwayland_uses_per_output_native_space() {
            self.xwayland_output_space
                .logical_rect_to_x11(rect, preferred_output)
        } else {
            Rectangle::new(
                (rect.x.round() as i32, rect.y.round() as i32).into(),
                (
                    (rect.width.round() as i32).max(1),
                    (rect.height.round() as i32).max(1),
                )
                    .into(),
            )
        }
    }

    /// Converts an incoming [`X11Surface`] geometry rectangle (in X11 physical pixel space under
    /// [`XWaylandScaleMode::Native`], or already logical under uniform modes) into compositor
    /// logical coordinates.
    #[must_use]
    pub fn x11_rect_to_logical(
        &self,
        rect: Rectangle<i32, Logical>,
        preferred_output: Option<OutputId>,
    ) -> Rect {
        if self.xwayland_uses_per_output_native_space() {
            self.xwayland_output_space
                .x11_rect_to_logical(rect, preferred_output)
        } else {
            Rect::new(
                rect.loc.x as f32,
                rect.loc.y as f32,
                rect.size.w.max(1) as f32,
                rect.size.h.max(1) as f32,
            )
        }
    }

    /// Returns the compositor logical bounding rectangle of `surface` (converting from per-output
    /// X11 pixel coordinates under [`XWaylandScaleMode::Native`]).
    #[must_use]
    pub fn x11_surface_logical_rect(&self, surface: &X11Surface) -> Rect {
        if !self.xwayland_uses_per_output_native_space() {
            return x11_surface_bounds(surface);
        }
        let preferred_output = self
            .x11_to_window
            .get(&surface.window_id())
            .and_then(|&win_id| self.core.output_for_window(win_id));
        self.x11_rect_to_logical(surface.geometry(), preferred_output)
    }

    /// Synchronizes XWayland per-output native coordinate space ([`XWaylandOutputSpace`]),
    /// `zxdg_output_v1` geometry, Smithay client scaling (`CompositorClientState::set_client_scale`),
    /// XRandR primary output, `XSETTINGS` (`Xft/DPI`, `Gdk/WindowScalingFactor`,
    /// `Gdk/UnscaledDPI`), scaled X11 root cursor, and (when non-headless) X11 `RESOURCE_MANAGER`
    /// `Xft.dpi` from the active non-mirrored enabled outputs and [`Self::xwayland_scale_mode`].
    pub fn sync_xwayland_scale(&mut self) {
        let new_space = XWaylandOutputSpace::from_registry(&self.outputs);
        let space_changed = new_space != self.xwayland_output_space;
        self.xwayland_output_space = new_space;

        let mode_changed = self.last_xwayland_scale_mode != Some(self.xwayland_scale_mode);
        self.last_xwayland_scale_mode = Some(self.xwayland_scale_mode);

        let client_scale = target_xwayland_client_scale(self);
        let dpi_scale = target_xwayland_dpi_scale(self);
        let (xft_dpi, gdk_scale, gdk_unscaled_dpi) = xft_dpi_for_scale(dpi_scale);
        let scale_120_for_cursor = (client_scale * 120.0).round().clamp(120.0, 480.0) as u32;

        let mut client_scale_changed = false;
        if let Some(ref client) = self.xwayland_client {
            let comp_state = if let Some(data) = client.get_data::<XWaylandClientData>() {
                Some(&data.compositor_state)
            } else {
                client
                    .get_data::<crate::state::ClientState>()
                    .map(|data| &data.compositor_state)
            };
            if let Some(comp_state) = comp_state {
                let prev_scale = comp_state.client_scale();
                if (prev_scale - client_scale).abs() > f64::EPSILON {
                    comp_state.set_client_scale(client_scale);
                    client_scale_changed = true;
                }
            }
        }

        if client_scale_changed {
            for out in self.outputs.iter() {
                out.wl_output.change_current_state(None, None, None, None);
            }
        }

        self.sync_xdg_outputs();

        if client_scale_changed || space_changed || mode_changed {
            self.sync_x11_geometries_force(true);
            let x11_win_ids: Vec<WindowId> = self.x11_to_window.values().copied().collect();
            for wid in x11_win_ids {
                let _ = self.sync_window_size_hints(wid);
            }
        }

        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        let primary_wl_output = self.primary_output().map(|out| out.wl_output.clone());
        if let Some(xwm) = self.xwm.as_mut() {
            if let Some(ref primary) = primary_wl_output
                && let Err(err) = xwm.set_randr_primary_output(Some(primary))
            {
                debug!(error = %err, "failed to set XWayland XRandR primary output");
            }
            let settings = [
                ("Xft/DPI".to_owned(), XSettingsValue::Integer(xft_dpi)),
                (
                    "Gdk/WindowScalingFactor".to_owned(),
                    XSettingsValue::Integer(gdk_scale),
                ),
                (
                    "Gdk/UnscaledDPI".to_owned(),
                    XSettingsValue::Integer(gdk_unscaled_dpi),
                ),
            ];
            if let Err(err) = xwm.set_xsettings(settings.into_iter()) {
                debug!(error = %err, "failed to update XWayland XSETTINGS");
            }
            apply_scaled_x11_cursor(xwm, scale_120_for_cursor, &cursor_theme, cursor_size);
        }

        let resource_dpi = (96.0 * dpi_scale).round() as i32;
        if !self.headless_mode
            && let Some(display) = self.xwayland_display.clone()
            && self.last_xwayland_xft_dpi != Some(resource_dpi)
        {
            self.last_xwayland_xft_dpi = Some(resource_dpi);
            publish_xft_dpi_async(display, resource_dpi);
        }
    }

    /// Updates the live XWayland root cursor bitmap using the active `(cursor_theme, cursor_size)`
    /// matched to XWayland's active Wayland `client_scale`.
    pub fn sync_xwayland_cursor(&mut self) {
        let scale_120 = if self.xwayland_uses_per_output_native_space() {
            120
        } else {
            let client_scale = target_xwayland_client_scale(self);
            (client_scale * 120.0).round().clamp(120.0, 480.0) as u32
        };
        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        if let Some(xwm) = self.xwm.as_mut() {
            apply_scaled_x11_cursor(xwm, scale_120, &cursor_theme, cursor_size);
        }
    }

    fn register_managed_x11_window(&mut self, window: X11Surface) {
        let x11_id = window.window_id();
        if self.x11_to_window.contains_key(&x11_id) {
            return;
        }

        let id = self.core.allocate_window_id();
        let auto_float = should_auto_float_x11(&window);
        let initial_raw_geo = window.geometry();
        let title = window.title();
        let class = window.class();
        let transient_parent = window
            .is_transient_for()
            .and_then(|parent_x11_id| self.x11_to_window.get(&parent_x11_id).copied())
            .filter(|&pid| pid != id && self.core.window(pid).is_some());
        let target_workspace =
            transient_parent.and_then(|pid| self.core.window(pid).map(|w| w.workspace));
        let predicted_output = transient_parent
            .and_then(|pid| self.core.output_for_window(pid))
            .or_else(|| Some(self.core.focused_output()));
        let initial_geo = if self.xwayland_uses_per_output_native_space() {
            if initial_raw_geo.loc.x == 0 && initial_raw_geo.loc.y == 0 {
                let (lw, lh) = self.xwayland_output_space.x11_size_to_logical(
                    initial_raw_geo.size.w,
                    initial_raw_geo.size.h,
                    predicted_output,
                    false,
                );
                Rectangle::new((0, 0).into(), (lw, lh).into())
            } else {
                let r = self.x11_rect_to_logical(initial_raw_geo, predicted_output);
                Rectangle::new(
                    (r.x.round() as i32, r.y.round() as i32).into(),
                    (
                        (r.width.round() as i32).max(1),
                        (r.height.round() as i32).max(1),
                    )
                        .into(),
                )
            }
        } else {
            initial_raw_geo
        };

        if let Some(wl) = window.wl_surface() {
            self.surface_to_window.insert(wl.id(), id);
        }

        self.x11_to_window.insert(x11_id, id);
        self.windows.insert(id, ManagedWindow::X11(window));
        info!(
            ?id,
            x11_id,
            %class,
            %title,
            auto_float,
            ?transient_parent,
            ?target_workspace,
            "mapped X11 window"
        );
        let is_target_floating_layout = target_workspace.map_or_else(
            || self.core.is_floating_layout(),
            |ws| self.core.is_workspace_floating_layout(ws),
        );
        let honor_floating_size = auto_float
            || (is_target_floating_layout
                && initial_geo.size.w >= 160
                && initial_geo.size.h >= 120);
        let effective_ws = target_workspace.unwrap_or_else(|| self.core.active_workspace());
        let (pre_maximized, pre_last_maximized_focus) =
            if honor_floating_size && effective_ws == self.core.active_workspace() {
                let pre: Vec<WindowId> = self
                    .core
                    .window_order()
                    .iter()
                    .copied()
                    .filter(|&wid| {
                        self.core
                            .window(wid)
                            .is_some_and(|w| w.workspace == effective_ws && w.maximized)
                    })
                    .collect();
                (pre, self.core.last_maximized_focus(effective_ws))
            } else {
                (Vec::new(), None)
            };

        if let Some(workspace) = target_workspace {
            self.dispatch(Action::WindowAddedOnWorkspace { id, workspace });
        } else {
            self.dispatch(Action::WindowAdded { id });
        }
        let was_focused_after_add = self.core.focused_window() == Some(id);
        self.foreign_toplevels
            .register::<Self>(&mut self.foreign_toplevel_list, id, title, class);
        self.sync_window_output_membership(id);
        let _ = self.sync_window_metadata(id);

        if honor_floating_size {
            let mut restored_maximized = false;
            if !pre_maximized.is_empty() {
                let exited_maximized: Vec<WindowId> = pre_maximized
                    .into_iter()
                    .filter(|&wid| {
                        wid != id
                            && self
                                .core
                                .window(wid)
                                .is_some_and(|w| w.workspace == effective_ws && !w.maximized)
                    })
                    .collect();
                for &mid in &exited_maximized {
                    if Some(mid) == pre_last_maximized_focus {
                        continue;
                    }
                    self.dispatch(Action::SetMaximized {
                        id: mid,
                        maximized: true,
                    });
                    restored_maximized = true;
                }
                if let Some(lmf) = pre_last_maximized_focus
                    && exited_maximized.contains(&lmf)
                {
                    self.dispatch(Action::SetMaximized {
                        id: lmf,
                        maximized: true,
                    });
                    restored_maximized = true;
                }
            }

            let insets = crate::ssd_input::floating_window_ssd_insets(
                self,
                id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let usable = self.usable_rect_for_window(id);
            let usable_x = usable.x.round() as i32;
            let usable_y = usable.y.round() as i32;
            let max_w = (usable.width.round() as i32).max(200);
            let max_h = (usable.height.round() as i32).max(120);
            let extra_w = (insets.left + insets.right).round() as i32;
            let extra_h = (insets.top + insets.bottom).round() as i32;
            let w = initial_geo
                .size
                .w
                .max(200)
                .saturating_add(extra_w)
                .min(max_w);
            let h = initial_geo
                .size
                .h
                .max(120)
                .saturating_add(extra_h)
                .min(max_h);
            let anchor_rect = transient_parent
                .and_then(|pid| self.core.window(pid).map(|pw| pw.desired_pose.rect))
                .filter(|r| r.width >= 1.0 && r.height >= 1.0)
                .unwrap_or(usable);
            let desired_x = initial_geo.loc.x - insets.left.round() as i32;
            let desired_y = initial_geo.loc.y - insets.top.round() as i32;
            let max_x = (usable_x + max_w - w).max(usable_x);
            let max_y = (usable_y + max_h - h).max(usable_y);
            let x = if initial_geo.loc.x > usable_x && desired_x >= usable_x && desired_x <= max_x {
                desired_x
            } else {
                let centered =
                    (anchor_rect.x + (anchor_rect.width - w as f32) * 0.5).round() as i32;
                centered.clamp(usable_x, max_x)
            };
            let y = if initial_geo.loc.y >= usable_y && desired_y >= usable_y && desired_y <= max_y
            {
                desired_y
            } else {
                let centered =
                    (anchor_rect.y + (anchor_rect.height - h as f32) * 0.5).round() as i32;
                centered.clamp(usable_y, max_y)
            };
            self.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(x as f32, y as f32, w as f32, h as f32),
            });
            if restored_maximized
                && was_focused_after_add
                && !self.core.is_locked()
                && !self.core.is_overview_active()
                && self.core.is_workspace_visible(effective_ws)
            {
                self.dispatch(Action::FocusWindow { id });
            }
        }

        let _ = self.sync_window_size_hints(id);
        self.sync_x11_geometries();
        if self.core.is_overview_active() && !self.recent_overview_close_requests.is_empty() {
            let _ = self.maybe_rescue_overview_close_modal_for_child(id);
        }
    }

    fn remove_x11_window(&mut self, window: &X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            self.prune_touch_points_for_surface(&wl.id());
        }
        let prev_or_len = self.override_redirect_windows.len();
        self.override_redirect_windows
            .retain(|w| w.window_id() != x11_id);
        if self.override_redirect_windows.len() != prev_or_len {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
            self.needs_redraw = true;
            return;
        }

        if let Some(id) = self.x11_to_window.remove(&x11_id) {
            self.stash.resume_window(id);
            self.recent_overview_close_requests.remove(&id);
            self.modal_windows.remove(&id);
            self.foreign_toplevels
                .remove(&mut self.foreign_toplevel_list, id);
            if let Some(win) = self.windows.remove(&id)
                && let Some(wl) = win.wl_surface()
            {
                self.prune_touch_points_for_surface(&wl.id());
                self.surface_to_window.remove(&wl.id());
            }
            info!(?id, x11_id, "unmapped/destroyed X11 window");
            self.dispatch(Action::WindowRemoved { id });
        }
    }

    /// Evaluates whether managed X11 window `win_id` should currently carry `_NET_WM_STATE_HIDDEN`
    /// based on workspace visibility, window stash state, overview mode, and active toplevel
    /// capture state.
    #[must_use]
    pub fn should_hide_x11_window(&self, win_id: WindowId) -> bool {
        let window_visible = self.is_window_visible(win_id) && !self.core.is_window_stashed(win_id);
        should_hide_x11_window(
            window_visible,
            self.core.is_overview_active(),
            self.is_window_actively_captured(win_id),
        )
    }

    /// Synchronizes `_NET_WM_STATE_HIDDEN` (`X11Surface::set_suspended`) on every managed X11
    /// window according to workspace visibility, overview mode, and active toplevel capture state.
    ///
    /// Deduplicates against [`X11Surface::is_minimized`] so X11 `_NET_WM_STATE` property updates
    /// are only sent on actual transitions.
    pub fn sync_x11_hidden_states(&self) {
        for (&win_id, managed) in &self.windows {
            let ManagedWindow::X11(x11) = managed else {
                continue;
            };
            let desired_hidden = self.should_hide_x11_window(win_id);
            if let Some(next_hidden) = x11_hidden_transition(x11.is_minimized(), desired_hidden)
                && let Err(err) = x11.set_suspended(next_hidden)
            {
                debug!(
                    ?win_id,
                    x11_id = x11.window_id(),
                    hidden = next_hidden,
                    error = %err,
                    "failed to update X11 _NET_WM_STATE_HIDDEN state"
                );
            }
        }
    }

    /// Synchronizes every active-workspace X11 window's authoritative `(x, y, w, h)` geometry and
    /// activation state with XWayland so Steam/X11 override-redirect menus spawn at the exact right
    /// screen coordinates, and updates `_NET_WM_STATE_HIDDEN` across all managed X11 windows.
    pub fn sync_x11_geometries(&self) {
        self.sync_x11_geometries_force(false);
    }

    fn sync_x11_geometries_force(&self, force_all: bool) {
        let focused = self.core.focused_window();
        if force_all {
            for (&win_id, managed) in &self.windows {
                let ManagedWindow::X11(x11) = managed else {
                    continue;
                };
                let Some(win) = self.core.window(win_id) else {
                    continue;
                };
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_rect = insets.content_rect(win.desired_pose.rect);
                let rect =
                    self.logical_rect_to_x11(content_rect, self.core.output_for_window(win_id));
                let _ = x11.configure(rect);
                let _ = x11.set_activated(focused == Some(win_id));
            }
            self.sync_x11_hidden_states();
            return;
        }

        for win in self.core.windows_back_to_front() {
            let Some(ManagedWindow::X11(x11)) = self.windows.get(&win.id) else {
                continue;
            };
            let insets = crate::ssd_input::desired_window_content_insets(
                self,
                win.id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let content_rect = insets.content_rect(win.desired_pose.rect);
            let rect = self.logical_rect_to_x11(content_rect, self.core.output_for_window(win.id));
            if x11.geometry() != rect {
                let _ = x11.configure(rect);
            }
            let _ = x11.set_activated(focused == Some(win.id));
        }
        self.sync_x11_hidden_states();
    }
}

/// Returns `true` for secondary X11 dialogs, splashes, utilities, or fixed-size windows (such as
/// Steam's updater/sign-in/notification dialogs) that should float at their requested size instead
/// of being stretched into a full tiled slot.
#[must_use]
pub fn should_auto_float_x11(window: &X11Surface) -> bool {
    if window.is_popup() {
        return true;
    }
    if matches!(
        window.window_type(),
        Some(
            WmWindowType::Dialog
                | WmWindowType::Splash
                | WmWindowType::Utility
                | WmWindowType::Notification
                | WmWindowType::Toolbar
                | WmWindowType::Menu
                | WmWindowType::PopupMenu
                | WmWindowType::DropdownMenu
                | WmWindowType::Tooltip
        )
    ) {
        return true;
    }
    if let Some(hints) = window.size_hints()
        && let (Some(min), Some(max)) = (hints.min_size, hints.max_size)
        && min.0 > 0
        && min.1 > 0
        && min == max
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        XWaylandRestartDecision, XWaylandRestartPolicy, XWaylandSupervisor,
        XWaylandSupervisorStatus,
    };

    #[test]
    fn restart_policy_defaults_and_bounded_exponential_backoff() {
        let policy = XWaylandRestartPolicy::default();
        assert_eq!(policy.initial_backoff, Duration::from_millis(500));
        assert_eq!(policy.max_backoff, Duration::from_secs(8));
        assert_eq!(policy.healthy_reset_window, Duration::from_secs(30));
        assert_eq!(policy.max_restarts_in_window, 5);
        assert_eq!(policy.crash_window, Duration::from_secs(60));

        assert_eq!(policy.backoff_for_attempt(0), Duration::from_millis(500));
        assert_eq!(policy.backoff_for_attempt(1), Duration::from_millis(500));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_secs(1));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_secs(2));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_secs(4));
        assert_eq!(policy.backoff_for_attempt(5), Duration::from_secs(8));
        assert_eq!(policy.backoff_for_attempt(6), Duration::from_secs(8));
        assert_eq!(policy.backoff_for_attempt(u32::MAX), Duration::from_secs(8));
    }

    #[test]
    fn supervisor_exponential_backoff_and_healthy_uptime_reset() {
        let policy = XWaylandRestartPolicy {
            max_restarts_in_window: 0,
            ..XWaylandRestartPolicy::default()
        };
        let mut sup = XWaylandSupervisor::new(policy);
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Starting);
        assert_eq!(sup.restart_count(), 0);
        assert!(!sup.is_shutting_down());

        let t0 = Instant::now();
        let mut now = t0;

        let expected = [
            (1_u32, Duration::from_millis(500)),
            (2, Duration::from_secs(1)),
            (3, Duration::from_secs(2)),
            (4, Duration::from_secs(4)),
            (5, Duration::from_secs(8)),
            (6, Duration::from_secs(8)),
        ];

        for (idx, (attempt, expected_backoff)) in expected.into_iter().enumerate() {
            sup.note_ready(now);
            assert_eq!(sup.status(), XWaylandSupervisorStatus::Running);
            assert_eq!(sup.next_wakeup(now), None);

            // Crash well before the 30s healthy reset threshold (29s on last iteration).
            let uptime = if idx + 1 == expected.len() {
                Duration::from_secs(29)
            } else {
                Duration::from_secs(1)
            };
            now += uptime;

            let decision = sup.record_failure(now);
            let expected_restart_at = now + expected_backoff;
            assert_eq!(
                decision,
                XWaylandRestartDecision::Scheduled {
                    attempt,
                    backoff: expected_backoff,
                    restart_at: expected_restart_at,
                }
            );
            assert_eq!(
                sup.status(),
                XWaylandSupervisorStatus::BackoffPending {
                    attempt,
                    restart_at: expected_restart_at,
                }
            );
            assert_eq!(sup.next_wakeup(now), Some(expected_backoff));
            assert!(!sup.is_restart_due(now));

            let half = expected_backoff / 2;
            assert_eq!(sup.next_wakeup(now + half), Some(expected_backoff - half));
            assert!(!sup.is_restart_due(now + half));

            now = expected_restart_at;
            assert_eq!(sup.next_wakeup(now), Some(Duration::ZERO));
            assert!(sup.is_restart_due(now));

            sup.note_respawned(now);
            assert_eq!(sup.status(), XWaylandSupervisorStatus::Starting);
            assert_eq!(sup.restart_count(), attempt);
            assert_eq!(sup.next_wakeup(now), None);
        }

        // Run healthy for >= 30s (exact boundary), then crash: backoff must reset to 500ms.
        sup.note_ready(now);
        now += Duration::from_secs(30);
        let reset_decision = sup.record_failure(now);
        assert_eq!(
            reset_decision,
            XWaylandRestartDecision::Scheduled {
                attempt: 1,
                backoff: Duration::from_millis(500),
                restart_at: now + Duration::from_millis(500),
            }
        );

        // Verify `note_healthy_tick` also resets the failure streak once >= 30s elapsed.
        now += Duration::from_millis(500);
        sup.note_respawned(now);
        sup.note_ready(now);
        now += Duration::from_secs(1);
        assert!(matches!(
            sup.record_failure(now),
            XWaylandRestartDecision::Scheduled { attempt: 2, .. }
        ));
        now += Duration::from_secs(1);
        sup.note_respawned(now);
        sup.note_ready(now);
        sup.note_healthy_tick(now + Duration::from_secs(31));
        now += Duration::from_secs(31);
        assert_eq!(
            sup.record_failure(now),
            XWaylandRestartDecision::Scheduled {
                attempt: 1,
                backoff: Duration::from_millis(500),
                restart_at: now + Duration::from_millis(500),
            }
        );
    }

    #[test]
    fn supervisor_circuit_breaker_caps_at_five_restarts_per_60s_window() {
        let policy = XWaylandRestartPolicy::default();
        let mut sup = XWaylandSupervisor::new(policy);
        let t0 = Instant::now();
        let mut now = t0;

        let expected_backoffs = [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
        ];

        for (idx, expected_backoff) in expected_backoffs.into_iter().enumerate() {
            let attempt = u32::try_from(idx + 1).expect("small attempt index");
            sup.note_ready(now);
            now += Duration::from_secs(1);
            assert_eq!(
                sup.record_failure(now),
                XWaylandRestartDecision::Scheduled {
                    attempt,
                    backoff: expected_backoff,
                    restart_at: now + expected_backoff,
                }
            );
            now += expected_backoff;
            assert!(sup.is_restart_due(now));
            sup.note_respawned(now);
        }
        assert_eq!(sup.restart_count(), 5);

        // 6th failure inside the 60s window trips the circuit breaker (cap = 5 restarts / 60s).
        sup.note_ready(now);
        now += Duration::from_secs(1);
        assert_eq!(
            sup.record_failure(now),
            XWaylandRestartDecision::CircuitOpened {
                restarts_in_window: 5,
            }
        );
        assert_eq!(
            sup.status(),
            XWaylandSupervisorStatus::CircuitOpen {
                restarts_in_window: 5,
            }
        );
        assert_eq!(sup.next_wakeup(now), None);
        assert!(!sup.is_restart_due(now + Duration::from_secs(300)));

        // Circuit breaker remains latched on subsequent failure reports even past 60s.
        assert_eq!(
            sup.record_failure(now + Duration::from_secs(120)),
            XWaylandRestartDecision::CircuitOpened {
                restarts_in_window: 5,
            }
        );
    }

    #[test]
    fn supervisor_sliding_window_expiry_allows_restart_after_60s() {
        let mut sup = XWaylandSupervisor::default();
        let t0 = Instant::now();

        // Record 5 restarts at t0 + 0s, 2s, 5s, 10s, 20s (at cap, not yet tripped).
        let failure_offsets = [0_u64, 2, 5, 10, 20];
        for (idx, offset) in failure_offsets.into_iter().enumerate() {
            let at = t0 + Duration::from_secs(offset);
            let decision = sup.record_failure(at);
            assert!(
                matches!(decision, XWaylandRestartDecision::Scheduled { attempt, .. } if attempt == u32::try_from(idx + 1).expect("small index")),
                "failure {idx} must schedule restart, got {decision:?}"
            );
            let respawn_at = match decision {
                XWaylandRestartDecision::Scheduled { restart_at, .. } => restart_at,
                other => panic!("expected Scheduled decision, got {other:?}"),
            };
            sup.note_respawned(respawn_at);
        }

        // Become ready at t0 + 40s, then crash at t0 + 60s:
        // - uptime is 20s (< 30s healthy reset), so consecutive backoff stays capped at 8s (attempt 6)
        // - oldest restart (at t0) is now 60s old (>= crash_window), so it is pruned (4 remain < 5)
        sup.note_ready(t0 + Duration::from_secs(40));
        let crash_after_expiry = t0 + Duration::from_secs(60);
        assert_eq!(
            sup.record_failure(crash_after_expiry),
            XWaylandRestartDecision::Scheduled {
                attempt: 6,
                backoff: Duration::from_secs(8),
                restart_at: crash_after_expiry + Duration::from_secs(8),
            }
        );

        // Respawn and run healthy past both healthy_reset_window (30s) and all earlier 60s entries.
        let respawn_at = crash_after_expiry + Duration::from_secs(8);
        sup.note_respawned(respawn_at);
        sup.note_ready(respawn_at);
        let later_crash = respawn_at + Duration::from_secs(65);
        assert_eq!(
            sup.record_failure(later_crash),
            XWaylandRestartDecision::Scheduled {
                attempt: 1,
                backoff: Duration::from_millis(500),
                restart_at: later_crash + Duration::from_millis(500),
            }
        );
    }

    #[test]
    fn supervisor_shutdown_suppresses_restarts_and_cancels_pending_backoff() {
        let mut sup = XWaylandSupervisor::default();
        let t0 = Instant::now();

        let scheduled = sup.record_failure(t0);
        assert!(matches!(
            scheduled,
            XWaylandRestartDecision::Scheduled { attempt: 1, .. }
        ));
        assert_eq!(sup.next_wakeup(t0), Some(Duration::from_millis(500)));

        // Intentional shutdown immediately cancels pending backoff and suppresses future failures.
        sup.shutdown();
        assert!(sup.is_shutting_down());
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Shutdown);
        assert_eq!(sup.next_wakeup(t0), None);
        assert!(!sup.is_restart_due(t0 + Duration::from_secs(10)));

        assert_eq!(
            sup.record_failure(t0 + Duration::from_secs(1)),
            XWaylandRestartDecision::Suppressed
        );
        assert_eq!(sup.next_wakeup(t0 + Duration::from_secs(1)), None);
        assert!(!sup.is_restart_due(t0 + Duration::from_secs(10)));

        // Late readiness or respawn notifications after shutdown remain inert.
        sup.note_ready(t0 + Duration::from_secs(2));
        sup.note_respawned(t0 + Duration::from_secs(2));
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Shutdown);
        assert_eq!(sup.restart_count(), 0);
    }

    #[test]
    fn xwayland_host_shutdown_never_schedules_restart_when_xwayland_is_installed() {
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        use crate::{state::KylverState, xwayland::XWaylandHost};

        if !std::path::Path::new("/usr/bin/Xwayland").exists() {
            return;
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xwayland-shutdown-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        let mut host = XWaylandHost::start(&mut state).expect("spawn XWaylandHost");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && state.xwayland_display.is_none() {
            display
                .dispatch_clients(&mut state)
                .expect("dispatch Wayland clients");
            host.dispatch(&mut state);
            display.flush_clients().expect("flush Wayland clients");
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(
            host.supervisor().status(),
            XWaylandSupervisorStatus::Running
        );
        assert_eq!(host.next_wakeup(Instant::now()), None);

        host.shutdown(&mut state);
        assert!(host.supervisor().is_shutting_down());
        assert_eq!(
            host.supervisor().status(),
            XWaylandSupervisorStatus::Shutdown
        );
        assert_eq!(host.next_wakeup(Instant::now()), None);
        assert!(!state.xwayland_needs_restart);

        // Even if a disconnect signal arrives after shutdown, dispatch must never restart.
        state.xwayland_needs_restart = true;
        host.dispatch(&mut state);
        assert_eq!(state.xwayland_restart_count, 0);
        assert_eq!(host.next_wakeup(Instant::now()), None);
        assert!(!state.xwayland_needs_restart);
    }

    #[test]
    fn compute_xwayland_scale_respects_modes_and_clamping() {
        use super::{XWaylandScaleMode, compute_xwayland_scale};

        // Auto mode rounds fractional output scales up to the next integer within 1.0..=4.0.
        assert!((compute_xwayland_scale(60, XWaylandScaleMode::Auto) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(120, XWaylandScaleMode::Auto) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(150, XWaylandScaleMode::Auto) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(180, XWaylandScaleMode::Auto) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(240, XWaylandScaleMode::Auto) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(300, XWaylandScaleMode::Auto) - 3.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(480, XWaylandScaleMode::Auto) - 4.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(720, XWaylandScaleMode::Auto) - 4.0).abs() < 1e-9);

        // Native mode preserves exact fractional scale clamped to 1.0..=4.0.
        assert!((compute_xwayland_scale(60, XWaylandScaleMode::Native) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(120, XWaylandScaleMode::Native) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(150, XWaylandScaleMode::Native) - 1.25).abs() < 1e-9);
        assert!((compute_xwayland_scale(180, XWaylandScaleMode::Native) - 1.5).abs() < 1e-9);
        assert!((compute_xwayland_scale(240, XWaylandScaleMode::Native) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(600, XWaylandScaleMode::Native) - 4.0).abs() < 1e-9);

        // Unscaled mode always forces 1.0x.
        assert!((compute_xwayland_scale(120, XWaylandScaleMode::Unscaled) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(240, XWaylandScaleMode::Unscaled) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(480, XWaylandScaleMode::Unscaled) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn xft_dpi_for_scale_computes_xsettings_values_and_sanitizes_bounds() {
        use super::{XSETTINGS_UNSCALED_DPI, xft_dpi_for_scale};

        assert_eq!(xft_dpi_for_scale(1.0), (98_304, 1, XSETTINGS_UNSCALED_DPI));
        assert_eq!(
            xft_dpi_for_scale(1.25),
            (122_880, 1, XSETTINGS_UNSCALED_DPI)
        );
        assert_eq!(xft_dpi_for_scale(1.5), (147_456, 2, XSETTINGS_UNSCALED_DPI));
        assert_eq!(xft_dpi_for_scale(2.0), (196_608, 2, XSETTINGS_UNSCALED_DPI));
        assert_eq!(xft_dpi_for_scale(3.0), (294_912, 3, XSETTINGS_UNSCALED_DPI));
        assert_eq!(xft_dpi_for_scale(4.0), (393_216, 4, XSETTINGS_UNSCALED_DPI));

        // Clamping & non-finite safety.
        assert_eq!(xft_dpi_for_scale(0.25), (98_304, 1, XSETTINGS_UNSCALED_DPI));
        assert_eq!(
            xft_dpi_for_scale(10.0),
            (393_216, 4, XSETTINGS_UNSCALED_DPI)
        );
        assert_eq!(
            xft_dpi_for_scale(f64::NAN),
            (98_304, 1, XSETTINGS_UNSCALED_DPI)
        );
        assert_eq!(
            xft_dpi_for_scale(f64::INFINITY),
            (98_304, 1, XSETTINGS_UNSCALED_DPI)
        );
    }

    #[test]
    fn should_hide_x11_window_truth_table_and_transition_dedup() {
        use super::{should_hide_x11_window, x11_hidden_transition};

        // Only hidden when NOT visible, overview NOT active, AND NOT actively captured.
        assert!(should_hide_x11_window(false, false, false));
        assert!(!should_hide_x11_window(true, false, false));
        assert!(!should_hide_x11_window(false, true, false));
        assert!(!should_hide_x11_window(false, false, true));
        assert!(!should_hide_x11_window(true, true, false));
        assert!(!should_hide_x11_window(true, false, true));
        assert!(!should_hide_x11_window(false, true, true));
        assert!(!should_hide_x11_window(true, true, true));

        // Transition deduplication: only emits Some(next) on actual state flips.
        assert_eq!(x11_hidden_transition(false, false), None);
        assert_eq!(x11_hidden_transition(true, true), None);
        assert_eq!(x11_hidden_transition(false, true), Some(true));
        assert_eq!(x11_hidden_transition(true, false), Some(false));
    }

    #[test]
    fn x11_hidden_policy_tracks_workspace_overview_capture_and_multimonitor() {
        use kylver_core::{Action, Size};
        use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget, OutputSummary};
        use kylver_tokens::ThemeStore;
        use smithay::reexports::wayland_server::Display;

        use crate::state::KylverState;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-x11-hidden-policy-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        // Disable animations so workspace switches settle immediately for the first assertions.
        {
            let mut tokens = state.theme_store.snapshot().tokens.clone();
            tokens.motion.animations_enabled = false;
            state.theme_store = ThemeStore::new(tokens);
        }

        let win_ws1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAddedOnWorkspace {
            id: win_ws1,
            workspace: 1,
        });
        let win_ws2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAddedOnWorkspace {
            id: win_ws2,
            workspace: 2,
        });
        let win_ws3 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAddedOnWorkspace {
            id: win_ws3,
            workspace: 3,
        });

        // 1. Single monitor on WS 1: WS 1 visible (unhidden), WS 2 & WS 3 inactive (hidden).
        assert!(!state.should_hide_x11_window(win_ws1));
        assert!(state.should_hide_x11_window(win_ws2));
        assert!(state.should_hide_x11_window(win_ws3));

        // 2. Switching to WS 2 hides WS 1 and immediately unhides WS 2.
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(state.should_hide_x11_window(win_ws1));
        assert!(!state.should_hide_x11_window(win_ws2));
        assert!(state.should_hide_x11_window(win_ws3));

        // 3. Returning to WS 1 immediately unhides WS 1 and hides WS 2.
        state.dispatch(Action::SwitchWorkspace(1));
        assert!(!state.should_hide_x11_window(win_ws1));
        assert!(state.should_hide_x11_window(win_ws2));

        // 4. Opening Overview immediately unhides off-workspace windows so thumbnails render.
        state.dispatch(Action::ToggleOverview);
        assert!(state.core.is_overview_active());
        assert!(!state.should_hide_x11_window(win_ws1));
        assert!(!state.should_hide_x11_window(win_ws2));
        assert!(!state.should_hide_x11_window(win_ws3));

        // Exiting Overview re-hides off-workspace windows.
        state.dispatch(Action::ToggleOverview);
        assert!(!state.core.is_overview_active());
        assert!(!state.should_hide_x11_window(win_ws1));
        assert!(state.should_hide_x11_window(win_ws2));
        assert!(state.should_hide_x11_window(win_ws3));

        // 5. Actively captured off-workspace window (native single-window recording) MUST stay
        //    unhidden while sibling uncaptured off-workspace windows remain hidden.
        state
            .execute_capture_action(CaptureAction::RecordStart {
                target: CaptureTarget::Window { id: win_ws2.0 },
                audio: CaptureAudioMode::None,
                include_cursor: false,
                fps: 30,
                save_path: None,
            })
            .expect("start single-window recording");
        assert!(state.is_window_actively_captured(win_ws2));
        assert!(!state.should_hide_x11_window(win_ws2));
        assert!(state.should_hide_x11_window(win_ws3));

        state
            .execute_capture_action(CaptureAction::RecordStop)
            .expect("stop single-window recording");
        assert!(!state.is_window_actively_captured(win_ws2));
        assert!(state.should_hide_x11_window(win_ws2));

        // 6. Multi-monitor: adding a second monitor displaying WS 2 keeps WS 2 unhidden while
        //    WS 3 (not displayed on any output) remains hidden.
        let out2 = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });
        state.dispatch(Action::FocusOutput { id: out2 });
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(
            !state.should_hide_x11_window(win_ws1),
            "primary output workspace 1 window must remain unhidden"
        );
        assert!(
            !state.should_hide_x11_window(win_ws2),
            "secondary output workspace 2 window must remain unhidden"
        );
        assert!(
            state.should_hide_x11_window(win_ws3),
            "unshown workspace 3 window must remain hidden"
        );

        // 7. Re-enable animations: during an active workspace slide, windows stay unhidden until
        //    the slide completes.
        {
            let mut tokens = state.theme_store.snapshot().tokens.clone();
            tokens.motion.animations_enabled = true;
            state.theme_store = ThemeStore::new(tokens);
        }
        state.dispatch(Action::SwitchWorkspace(3));
        assert!(state.reconciler.is_workspace_sliding());
        assert!(
            !state.should_hide_x11_window(win_ws2),
            "outgoing window stays unhidden during workspace slide animation"
        );
        assert!(
            !state.should_hide_x11_window(win_ws3),
            "incoming window immediately unhides on switch"
        );
        for _ in 0..120 {
            let _ = state
                .reconciler
                .reconcile_with_animations(&state.core, 1.0 / 60.0, true);
        }
        assert!(!state.reconciler.is_workspace_sliding());
        assert!(
            state.should_hide_x11_window(win_ws2),
            "outgoing window transitions to hidden once slide finishes"
        );
        assert!(!state.should_hide_x11_window(win_ws3));

        // 8. Window Stash integration: stashing a visible window hides it while desktop is active,
        //    opening Overview unhides it for live card previews, and unstashing unhides it.
        state.dispatch(Action::StashWindow(win_ws1));
        assert!(state.core.is_window_stashed(win_ws1));
        assert!(
            state.should_hide_x11_window(win_ws1),
            "stashed window must be marked hidden outside overview"
        );
        state.dispatch(Action::ToggleOverview);
        assert!(state.core.is_overview_active());
        assert!(
            !state.should_hide_x11_window(win_ws1),
            "stashed window must unhide when overview opens"
        );
        state.dispatch(Action::ToggleOverview);
        assert!(state.should_hide_x11_window(win_ws1));
        state.dispatch(Action::UnstashWindow {
            id: win_ws1,
            target_workspace: 1,
        });
        assert!(!state.core.is_window_stashed(win_ws1));
        assert!(
            !state.should_hide_x11_window(win_ws1),
            "unstashed window on active workspace must immediately unhide"
        );
    }

    #[test]
    fn xwayland_selection_bridge_state_machine_covers_copy_focus_x11_clear_and_disconnect() {
        use smithay::wayland::selection::SelectionTarget;

        use super::XWaylandSelectionBridge;

        let mut bridge = XWaylandSelectionBridge::new();
        assert!(bridge.pending_readvertisements(false, false).is_empty());

        let clip_mimes = vec![
            "text/plain;charset=utf-8".to_owned(),
            "UTF8_STRING".to_owned(),
        ];
        let prim_mimes = vec!["text/plain".to_owned()];

        // 1. Wayland copy while non-XWayland focused queues both Clipboard and Primary.
        bridge.record_wayland_selection(
            SelectionTarget::Clipboard,
            Some(clip_mimes.clone()),
            false,
        );
        bridge.record_wayland_selection(SelectionTarget::Primary, Some(prim_mimes.clone()), false);
        assert_eq!(
            bridge.tracked_mimes(SelectionTarget::Clipboard),
            Some(clip_mimes.as_slice())
        );
        assert_eq!(
            bridge.tracked_mimes(SelectionTarget::Primary),
            Some(prim_mimes.as_slice())
        );
        assert!(!bridge.is_advertised_while_xwayland_focused(SelectionTarget::Clipboard));
        assert_eq!(
            bridge.pending_readvertisements(false, false),
            vec![
                (SelectionTarget::Clipboard, clip_mimes.clone()),
                (SelectionTarget::Primary, prim_mimes.clone()),
            ]
        );

        // 2. Marking advertised deduplicates subsequent X11 -> X11 focus changes.
        bridge.mark_advertised_while_xwayland_focused(SelectionTarget::Clipboard);
        assert!(bridge.is_advertised_while_xwayland_focused(SelectionTarget::Clipboard));
        assert_eq!(
            bridge.pending_readvertisements(false, false),
            vec![(SelectionTarget::Primary, prim_mimes.clone())]
        );
        bridge.mark_advertised_while_xwayland_focused(SelectionTarget::Primary);
        assert!(bridge.pending_readvertisements(false, false).is_empty());

        // 3. XWayland disconnect resets advertised flags while retaining surviving Wayland MIMEs.
        bridge.on_xwayland_disconnected();
        assert_eq!(
            bridge.pending_readvertisements(false, false),
            vec![
                (SelectionTarget::Clipboard, clip_mimes.clone()),
                (SelectionTarget::Primary, prim_mimes.clone()),
            ]
        );

        // 4. X11-owned selection guard prevents ping-pong loop both via explicit flag and via
        //    `record_x11_selection`.
        assert_eq!(
            bridge.pending_readvertisements(true, false),
            vec![(SelectionTarget::Primary, prim_mimes.clone())]
        );
        bridge.record_x11_selection(SelectionTarget::Clipboard);
        assert_eq!(bridge.tracked_mimes(SelectionTarget::Clipboard), None);
        assert_eq!(
            bridge.pending_readvertisements(false, false),
            vec![(SelectionTarget::Primary, prim_mimes)]
        );

        // 5. Clearing selection (`None` or empty `Vec`) never re-advertises.
        bridge.record_wayland_selection(SelectionTarget::Primary, Some(Vec::new()), false);
        assert_eq!(bridge.tracked_mimes(SelectionTarget::Primary), None);
        assert!(bridge.pending_readvertisements(false, false).is_empty());

        bridge.record_wayland_selection(SelectionTarget::Clipboard, Some(clip_mimes), true);
        assert!(bridge.is_advertised_while_xwayland_focused(SelectionTarget::Clipboard));
        assert!(bridge.pending_readvertisements(false, false).is_empty());

        bridge.clear_all();
        assert_eq!(bridge.tracked_mimes(SelectionTarget::Clipboard), None);
        assert_eq!(bridge.tracked_mimes(SelectionTarget::Primary), None);
    }

    #[test]
    fn focus_change_to_xwayland_readvertises_wayland_and_persisted_selections_without_x11_loop() {
        use std::{os::unix::net::UnixStream, sync::Arc};

        use kylver_core::{Action, Size};
        use smithay::{
            reexports::wayland_server::Display, utils::SERIAL_COUNTER,
            wayland::selection::SelectionTarget,
        };
        use wayland_client::{
            Connection, Dispatch, Proxy, QueueHandle,
            protocol::{
                wl_compositor::WlCompositor,
                wl_registry::{self, WlRegistry},
                wl_seat::WlSeat,
                wl_surface::WlSurface as ClientWlSurface,
            },
        };
        use wayland_protocols::ext::data_control::v1::client::{
            ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
            ext_data_control_manager_v1::ExtDataControlManagerV1,
            ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
            ext_data_control_source_v1::{self, ExtDataControlSourceV1},
        };

        use crate::{
            focus::FocusTarget,
            state::{ClientState, KylverState},
        };

        #[derive(Default)]
        struct TestApp {
            compositor: Option<WlCompositor>,
            seat: Option<WlSeat>,
            dc_mgr: Option<ExtDataControlManagerV1>,
            dc_dev: Option<ExtDataControlDeviceV1>,
        }

        impl Dispatch<WlRegistry, ()> for TestApp {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat =
                                Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                        }
                        "ext_data_control_manager_v1" => {
                            state.dc_mgr = Some(reg.bind::<ExtDataControlManagerV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientWlSurface, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSeat, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &WlSeat,
                _: wayland_client::protocol::wl_seat::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtDataControlManagerV1, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &ExtDataControlManagerV1,
                _: wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtDataControlDeviceV1, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &ExtDataControlDeviceV1,
                _: ext_data_control_device_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
            wayland_client::event_created_child!(TestApp, ExtDataControlDeviceV1, [
                ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
            ]);
        }
        impl Dispatch<ExtDataControlOfferV1, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &ExtDataControlOfferV1,
                _: ext_data_control_offer_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtDataControlSourceV1, ()> for TestApp {
            fn event(
                _: &mut Self,
                _: &ExtDataControlSourceV1,
                _: ext_data_control_source_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        fn pump(
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            conn: &Connection,
            eq: &mut wayland_client::EventQueue<TestApp>,
            app: &mut TestApp,
        ) {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                let _ = eq.dispatch_pending(app);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(app);
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-x11-clipboard-readvertise-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        state.test_record_xwm_readvertisements = true;

        // Client 1: native Wayland app with two surfaces and a data-control device.
        let (wl_srv_sock, wl_cli_sock) = UnixStream::pair().expect("wl socketpair");
        let wl_server_client = display
            .handle()
            .insert_client(wl_srv_sock, Arc::new(ClientState::default()))
            .expect("insert wl client");
        let wl_conn = Connection::from_socket(wl_cli_sock).expect("wl conn");
        let mut wl_eq = wl_conn.new_event_queue::<TestApp>();
        let wl_qh = wl_eq.handle();
        let _wl_reg = wl_conn.display().get_registry(&wl_qh, ());
        let mut wl_app = TestApp::default();
        pump(&mut display, &mut state, &wl_conn, &mut wl_eq, &mut wl_app);

        let wl_comp = wl_app.compositor.clone().expect("wl_compositor");
        let wl_s1 = wl_comp.create_surface(&wl_qh, ());
        let wl_s2 = wl_comp.create_surface(&wl_qh, ());
        wl_s1.commit();
        wl_s2.commit();
        let dc_mgr = wl_app.dc_mgr.clone().expect("ext_data_control_manager_v1");
        let dc_seat = wl_app.seat.clone().expect("wl_seat");
        wl_app.dc_dev = Some(dc_mgr.get_data_device(&dc_seat, &wl_qh, ()));
        pump(&mut display, &mut state, &wl_conn, &mut wl_eq, &mut wl_app);

        let wl_srv_s1 = wl_server_client
            .object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
                &display.handle(),
                wl_s1.id().protocol_id(),
            )
            .expect("server wl_s1");
        let wl_srv_s2 = wl_server_client
            .object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
                &display.handle(),
                wl_s2.id().protocol_id(),
            )
            .expect("server wl_s2");

        // Client 2: simulated Xwayland client with two X11 surfaces.
        let (xw_srv_sock, xw_cli_sock) = UnixStream::pair().expect("xw socketpair");
        let xw_server_client = display
            .handle()
            .insert_client(xw_srv_sock, Arc::new(ClientState::default()))
            .expect("insert xw client");
        state.xwayland_client = Some(xw_server_client.clone());
        let xw_conn = Connection::from_socket(xw_cli_sock).expect("xw conn");
        let mut xw_eq = xw_conn.new_event_queue::<TestApp>();
        let xw_qh = xw_eq.handle();
        let _xw_reg = xw_conn.display().get_registry(&xw_qh, ());
        let mut xw_app = TestApp::default();
        pump(&mut display, &mut state, &xw_conn, &mut xw_eq, &mut xw_app);

        let xw_comp = xw_app.compositor.clone().expect("xw compositor");
        let xw_s1 = xw_comp.create_surface(&xw_qh, ());
        let xw_s2 = xw_comp.create_surface(&xw_qh, ());
        xw_s1.commit();
        xw_s2.commit();
        pump(&mut display, &mut state, &xw_conn, &mut xw_eq, &mut xw_app);

        let xw_srv_s1 = xw_server_client
            .object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
                &display.handle(),
                xw_s1.id().protocol_id(),
            )
            .expect("server xw_s1");
        let xw_srv_s2 = xw_server_client
            .object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
                &display.handle(),
                xw_s2.id().protocol_id(),
            )
            .expect("server xw_s2");

        let keyboard = state.keyboard.clone();

        // 1. Focus Wayland window 1, then copy Clipboard + Primary from Wayland app.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(wl_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        let clip_src = dc_mgr.create_data_source(&wl_qh, ());
        clip_src.offer("text/plain;charset=utf-8".to_owned());
        clip_src.offer("UTF8_STRING".to_owned());
        let prim_src = dc_mgr.create_data_source(&wl_qh, ());
        prim_src.offer("text/plain".to_owned());
        let dc_dev = wl_app.dc_dev.as_ref().expect("dc_dev");
        dc_dev.set_selection(Some(&clip_src));
        dc_dev.set_primary_selection(Some(&prim_src));
        pump(&mut display, &mut state, &wl_conn, &mut wl_eq, &mut wl_app);
        assert!(state.test_xwm_selection_readvertisements.is_empty());

        // 2. Focus moves to another native Wayland window -> MUST NOT re-advertise to X11.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(wl_srv_s2.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(
            state.test_xwm_selection_readvertisements.is_empty(),
            "Wayland -> Wayland focus change must not re-advertise to X11"
        );

        // 3. Focus moves to XWayland window 1 -> MUST re-advertise BOTH Clipboard and Primary with
        //    exact MIME types.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(xw_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert_eq!(
            state.test_xwm_selection_readvertisements,
            vec![
                (
                    SelectionTarget::Clipboard,
                    vec![
                        "text/plain;charset=utf-8".to_owned(),
                        "UTF8_STRING".to_owned()
                    ]
                ),
                (SelectionTarget::Primary, vec!["text/plain".to_owned()]),
            ]
        );
        state.test_xwm_selection_readvertisements.clear();

        // 4. Focus moves between two XWayland windows -> already advertised while XWayland had
        //    focus, so MUST NOT redundantly re-advertise.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(xw_srv_s2.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(
            state.test_xwm_selection_readvertisements.is_empty(),
            "X11 -> X11 focus change must not redundantly re-advertise"
        );

        // 5. Compositor-persisted clipboard published while Wayland focused -> focus moves to
        //    XWayland -> MUST re-advertise persisted Clipboard MIME types.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(wl_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(state.publish_compositor_clipboard(vec![(
            "image/png".to_owned(),
            vec![0x89, b'P', b'N', b'G'],
        )]));
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(xw_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert_eq!(
            state.test_xwm_selection_readvertisements,
            vec![(SelectionTarget::Clipboard, vec!["image/png".to_owned()])]
        );
        state.test_xwm_selection_readvertisements.clear();

        // 6. X11-owned selection (`record_x11_selection`) MUST NOT re-advertise back to X11
        //    (prevents ping-pong loop).
        state
            .xwayland_selection_bridge
            .record_x11_selection(SelectionTarget::Clipboard);
        state
            .xwayland_selection_bridge
            .record_x11_selection(SelectionTarget::Primary);
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(wl_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(xw_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(
            state.test_xwm_selection_readvertisements.is_empty(),
            "X11-owned selections must never re-advertise back to XWayland"
        );

        // 7. Cleared selection (`None`) MUST NOT re-advertise on focus move to XWayland.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(wl_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        let clip_src2 = dc_mgr.create_data_source(&wl_qh, ());
        clip_src2.offer("text/plain".to_owned());
        let dc_dev = wl_app.dc_dev.clone().expect("dc_dev");
        dc_dev.set_selection(Some(&clip_src2));
        pump(&mut display, &mut state, &wl_conn, &mut wl_eq, &mut wl_app);
        dc_dev.set_selection(None);
        dc_dev.set_primary_selection(None);
        pump(&mut display, &mut state, &wl_conn, &mut wl_eq, &mut wl_app);
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(xw_srv_s1.clone())),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(
            state.test_xwm_selection_readvertisements.is_empty(),
            "cleared selection must not re-advertise"
        );

        // 8. Session lock clears bridge and suppresses re-advertisement while locked.
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(wl_srv_s1)),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(state.publish_compositor_clipboard(vec![(
            "text/plain".to_owned(),
            b"before-lock".to_vec(),
        )]));
        state.dispatch(Action::LockSession);
        assert!(
            state
                .xwayland_selection_bridge
                .tracked_mimes(SelectionTarget::Clipboard)
                .is_none()
        );
        keyboard.set_focus(
            &mut state,
            Some(FocusTarget::Wayland(xw_srv_s1)),
            SERIAL_COUNTER.next_serial(),
        );
        assert!(state.test_xwm_selection_readvertisements.is_empty());
    }

    #[test]
    fn xwayland_scale_mode_defaults_to_native_per_output_space() {
        use super::XWaylandScaleMode;

        assert_eq!(XWaylandScaleMode::default(), XWaylandScaleMode::Native);
        assert!(XWaylandScaleMode::Native.uses_per_output_native_space());
        assert!(!XWaylandScaleMode::Auto.uses_per_output_native_space());
        assert!(!XWaylandScaleMode::Unscaled.uses_per_output_native_space());
    }

    #[test]
    fn xwayland_output_space_single_4k_fractional_rotated_and_non_integer_divisible() {
        use kylver_core::{OutputId, Rect};
        use smithay::utils::{Logical, Rectangle};

        use super::{XWaylandOutputSpace, XWaylandOutputSpec};

        // 1. Single 4K output at 1.5x (logical 2560x1440): X11 sees exact 3840x2160.
        let space = XWaylandOutputSpace::from_specs(&[XWaylandOutputSpec {
            output_id: OutputId(1),
            logical_rect: Rect::new(0.0, 0.0, 2560.0, 1440.0),
            physical_size: (3840, 2160),
            scale_120: 180,
        }]);
        let entry = space.entry_for_output(OutputId(1)).expect("output 1");
        assert_eq!(
            entry.x11_rect,
            Rectangle::new((0, 0).into(), (3840, 2160).into())
        );
        assert!((entry.scale_x - 1.5).abs() < 1e-9);
        assert!((entry.scale_y - 1.5).abs() < 1e-9);
        assert_eq!(
            space.logical_rect_to_x11(Rect::new(0.0, 0.0, 2560.0, 1440.0), Some(OutputId(1))),
            Rectangle::new((0, 0).into(), (3840, 2160).into()),
        );
        assert_eq!(
            space.x11_rect_to_logical(
                Rectangle::<i32, Logical>::new((0, 0).into(), (3840, 2160).into()),
                Some(OutputId(1)),
            ),
            Rect::new(0.0, 0.0, 2560.0, 1440.0),
        );

        // 2. Rotated 4K portrait (Transform::_90: oriented physical 2160x3840, logical 1440x2560).
        let portrait = XWaylandOutputSpace::from_specs(&[XWaylandOutputSpec {
            output_id: OutputId(1),
            logical_rect: Rect::new(0.0, 0.0, 1440.0, 2560.0),
            physical_size: (2160, 3840),
            scale_120: 180,
        }]);
        let p_entry = portrait
            .entry_for_output(OutputId(1))
            .expect("portrait output");
        assert_eq!(
            p_entry.x11_rect,
            Rectangle::new((0, 0).into(), (2160, 3840).into())
        );
        assert_eq!(
            portrait.logical_rect_to_x11(Rect::new(0.0, 0.0, 1440.0, 2560.0), Some(OutputId(1))),
            Rectangle::new((0, 0).into(), (2160, 3840).into()),
        );

        // 3. Non-integer-divisible 2560x1440 @ 1.5x (logical 1707x960): fullscreen maps to exact
        //    2560x1440 (not 2561x1440) and split halves tile seamlessly with zero gap/overlap.
        let qhd = XWaylandOutputSpace::from_specs(&[XWaylandOutputSpec {
            output_id: OutputId(1),
            logical_rect: Rect::new(0.0, 0.0, 1707.0, 960.0),
            physical_size: (2560, 1440),
            scale_120: 180,
        }]);
        assert_eq!(
            qhd.logical_rect_to_x11(Rect::new(0.0, 0.0, 1707.0, 960.0), Some(OutputId(1))),
            Rectangle::new((0, 0).into(), (2560, 1440).into()),
        );
        let left = qhd.logical_rect_to_x11(Rect::new(0.0, 0.0, 853.0, 960.0), Some(OutputId(1)));
        let right = qhd.logical_rect_to_x11(Rect::new(853.0, 0.0, 854.0, 960.0), Some(OutputId(1)));
        assert_eq!(left.loc.x, 0);
        assert_eq!(left.loc.x + left.size.w, right.loc.x);
        assert_eq!(right.loc.x + right.size.w, 2560);
    }

    #[test]
    fn xwayland_output_space_mixed_scale_multi_output_non_overlapping_and_roundtrip() {
        use kylver_core::{OutputId, Rect};
        use smithay::utils::{Logical, Rectangle};

        use super::{XWaylandOutputSpace, XWaylandOutputSpec, x11_rects_overlap};

        let assert_no_overlaps_and_non_negative = |space: &XWaylandOutputSpace| {
            let entries = space.entries();
            for (i, a) in entries.iter().enumerate() {
                assert!(
                    a.x11_rect.loc.x >= 0 && a.x11_rect.loc.y >= 0,
                    "X11 origin must be non-negative: {:?}",
                    a.x11_rect
                );
                for b in &entries[(i + 1)..] {
                    assert!(
                        !x11_rects_overlap(
                            a.x11_rect.loc.x,
                            a.x11_rect.loc.y,
                            a.x11_rect.size.w,
                            a.x11_rect.size.h,
                            b.x11_rect,
                        ),
                        "X11 output rects must never overlap: {:?} vs {:?}",
                        a.x11_rect,
                        b.x11_rect
                    );
                }
            }
        };

        // Case 1 (Issue #169 repro): A = 1600x900 @ 1.0x at (0,0), B = 3840x2160 @ 1.5x at (1600,0).
        let space = XWaylandOutputSpace::from_specs(&[
            XWaylandOutputSpec {
                output_id: OutputId(1),
                logical_rect: Rect::new(0.0, 0.0, 1600.0, 900.0),
                physical_size: (1600, 900),
                scale_120: 120,
            },
            XWaylandOutputSpec {
                output_id: OutputId(2),
                logical_rect: Rect::new(1600.0, 0.0, 2560.0, 1440.0),
                physical_size: (3840, 2160),
                scale_120: 180,
            },
        ]);
        assert_no_overlaps_and_non_negative(&space);
        assert_eq!(
            space.entry_for_output(OutputId(1)).expect("A").x11_rect,
            Rectangle::new((0, 0).into(), (1600, 900).into())
        );
        assert_eq!(
            space.entry_for_output(OutputId(2)).expect("B").x11_rect,
            Rectangle::new((1600, 0).into(), (3840, 2160).into())
        );

        // Fullscreen & floating configure round-trip on both outputs.
        assert_eq!(
            space.logical_rect_to_x11(Rect::new(0.0, 0.0, 1600.0, 900.0), Some(OutputId(1))),
            Rectangle::new((0, 0).into(), (1600, 900).into()),
        );
        assert_eq!(
            space.logical_rect_to_x11(Rect::new(1600.0, 0.0, 2560.0, 1440.0), Some(OutputId(2))),
            Rectangle::new((1600, 0).into(), (3840, 2160).into()),
        );
        let float_x11 =
            space.logical_rect_to_x11(Rect::new(1700.0, 100.0, 1000.0, 800.0), Some(OutputId(2)));
        assert_eq!(
            float_x11,
            Rectangle::new((1750, 150).into(), (1500, 1200).into())
        );
        assert_eq!(
            space.x11_rect_to_logical(float_x11, Some(OutputId(2))),
            Rect::new(1700.0, 100.0, 1000.0, 800.0),
        );

        // Override-redirect popups on B and A map to exact parent-aligned logical coords.
        let or_on_b = space.x11_rect_to_logical(
            Rectangle::<i32, Logical>::new((2050, 210).into(), (300, 450).into()),
            None,
        );
        assert_eq!(or_on_b, Rect::new(1900.0, 140.0, 200.0, 300.0));
        let or_on_a = space.x11_rect_to_logical(
            Rectangle::<i32, Logical>::new((200, 100).into(), (200, 300).into()),
            None,
        );
        assert_eq!(or_on_a, Rect::new(200.0, 100.0, 200.0, 300.0));

        // Case 2 (Reversed): B (4K @ 1.5x) on left at (0,0), A (1600x900 @ 1.0x) on right at (2560,0).
        // A must be shifted to x=3840 so it does not overlap B [0..3840].
        let reversed = XWaylandOutputSpace::from_specs(&[
            XWaylandOutputSpec {
                output_id: OutputId(2),
                logical_rect: Rect::new(0.0, 0.0, 2560.0, 1440.0),
                physical_size: (3840, 2160),
                scale_120: 180,
            },
            XWaylandOutputSpec {
                output_id: OutputId(1),
                logical_rect: Rect::new(2560.0, 0.0, 1600.0, 900.0),
                physical_size: (1600, 900),
                scale_120: 120,
            },
        ]);
        assert_no_overlaps_and_non_negative(&reversed);
        assert_eq!(
            reversed.entry_for_output(OutputId(2)).expect("B").x11_rect,
            Rectangle::new((0, 0).into(), (3840, 2160).into())
        );
        assert_eq!(
            reversed.entry_for_output(OutputId(1)).expect("A").x11_rect,
            Rectangle::new((3840, 0).into(), (1600, 900).into())
        );
        let a_fs_x11 =
            reversed.logical_rect_to_x11(Rect::new(2560.0, 0.0, 1600.0, 900.0), Some(OutputId(1)));
        assert_eq!(
            a_fs_x11,
            Rectangle::new((3840, 0).into(), (1600, 900).into())
        );
        assert_eq!(
            reversed.x11_rect_to_logical(a_fs_x11, Some(OutputId(1))),
            Rect::new(2560.0, 0.0, 1600.0, 900.0),
        );

        // Case 3 (Vertical stack): B on top, A below B.
        let vertical = XWaylandOutputSpace::from_specs(&[
            XWaylandOutputSpec {
                output_id: OutputId(2),
                logical_rect: Rect::new(0.0, 0.0, 2560.0, 1440.0),
                physical_size: (3840, 2160),
                scale_120: 180,
            },
            XWaylandOutputSpec {
                output_id: OutputId(1),
                logical_rect: Rect::new(0.0, 1440.0, 1600.0, 900.0),
                physical_size: (1600, 900),
                scale_120: 120,
            },
        ]);
        assert_no_overlaps_and_non_negative(&vertical);
        assert_eq!(
            vertical.entry_for_output(OutputId(2)).expect("B").x11_rect,
            Rectangle::new((0, 0).into(), (3840, 2160).into())
        );
        assert_eq!(
            vertical.entry_for_output(OutputId(1)).expect("A").x11_rect,
            Rectangle::new((0, 2160).into(), (1600, 900).into())
        );

        // Case 4 (Negative logical origin + 3 mixed-scale outputs).
        let triple = XWaylandOutputSpace::from_specs(&[
            XWaylandOutputSpec {
                output_id: OutputId(1),
                logical_rect: Rect::new(-1920.0, 0.0, 1920.0, 1080.0),
                physical_size: (1920, 1080),
                scale_120: 120,
            },
            XWaylandOutputSpec {
                output_id: OutputId(2),
                logical_rect: Rect::new(0.0, 0.0, 2560.0, 1440.0),
                physical_size: (3840, 2160),
                scale_120: 180,
            },
            XWaylandOutputSpec {
                output_id: OutputId(3),
                logical_rect: Rect::new(2560.0, 0.0, 2048.0, 1152.0),
                physical_size: (2560, 1440),
                scale_120: 150,
            },
        ]);
        assert_no_overlaps_and_non_negative(&triple);
        assert_eq!(
            triple.entry_for_output(OutputId(1)).expect("left").x11_rect,
            Rectangle::new((0, 0).into(), (1920, 1080).into())
        );
        assert_eq!(
            triple.entry_for_output(OutputId(2)).expect("mid").x11_rect,
            Rectangle::new((1920, 0).into(), (3840, 2160).into())
        );
        assert_eq!(
            triple
                .entry_for_output(OutputId(3))
                .expect("right")
                .x11_rect,
            Rectangle::new((5760, 0).into(), (2560, 1440).into())
        );
    }
}
