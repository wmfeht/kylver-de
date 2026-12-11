//! Compiles a [`ResolvedDecoration`] into Rune GPU [`Instance`] records (plus optional
//! [`GradientRingEffect`] payloads for angled/conic/multi-stop gradient borders), choosing
//! automatically between the zero-churn **9-slice fast path** and the **full-frame path**.

use std::f32::consts::TAU;

use kylver_core::{BorderPlacement, GlowPlacement, GradientKind, MAX_DECORATION_GRADIENT_STOPS};
use rune::Color;
use rune::render::{
    Instance, KIND_DASHED, KIND_EFFECT, KIND_GRADIENT, KIND_INSET, KIND_RECT, KIND_SHADOW, NO_CLIP,
};

use crate::resolve::{
    BleedInsets, ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedShadowLayer,
};

/// Which compositing layer a compiled decoration pass targets relative to the client surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DecorationPass {
    /// Drawn behind the client window surface (drop shadows + outer glows).
    Underlay,
    /// Drawn above/around the client window edge (borders + inner rim glow).
    Overlay,
}

/// GPU payload for an angled linear, conic, or multi-stop (>2 stop) rounded-rect border ring
/// rendered inline inside Rune's render pass at a `KIND_EFFECT` marker.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientRingEffect {
    /// Outer border rectangle `[x, y, width, height]` in target surface pixels.
    pub rect: [f32; 4],
    /// Signed per-corner radii `[tl, tr, br, bl]` in pixels (negative = continuous).
    pub radii: [f32; 4],
    /// Per-side border stroke widths `[top, right, bottom, left]` in pixels.
    pub widths: [f32; 4],
    /// Linear or conic sweep mode.
    pub kind: GradientKind,
    /// Effective gradient angle in radians (including continuous animation rotation).
    pub angle_rad: f32,
    /// Number of valid entries in [`Self::stops`] (`2..=8`).
    pub stop_count: u32,
    /// Ordered stop positions (`[0..1]`) and sRGB premultiplied RGBA colors.
    pub stops: [(f32, [f32; 4]); MAX_DECORATION_GRADIENT_STOPS],
}

/// Stage A texture allocation and compositing strategy for a compiled pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderMode {
    /// Tiny canonical square/rectangular patch rendered once per unique `cache_key` and
    /// composited as 8 non-overlapping edge/corner quads (omitting the hollow center).
    ///
    /// Incurs **zero** GPU work during 120 Hz spring resizes/drags and shares one GPU texture
    /// across all windows in identical visual states.
    NineSlice {
        /// Canonical patch width in pixels.
        patch_width: u32,
        /// Canonical patch height in pixels.
        patch_height: u32,
        /// Left corner slice width in pixels (includes `bleed.left`).
        slice_left: u32,
        /// Top corner slice height in pixels (includes `bleed.top`).
        slice_top: u32,
        /// Right corner slice width in pixels (includes `bleed.right`).
        slice_right: u32,
        /// Bottom corner slice height in pixels (includes `bleed.bottom`).
        slice_bottom: u32,
        /// Outward bleed beyond the client rectangle.
        bleed: BleedInsets,
        /// Content hash uniquely identifying the rendered patch pixels.
        cache_key: u64,
    },
    /// Full window-plus-bleed render target (used for aspect-dependent angled/conic/vertical
    /// gradient borders, dashed borders, or windows narrower than `2 * slice`).
    FullFrame {
        /// Exact decoration surface width (`window_w + bleed.left + bleed.right`).
        width: u32,
        /// Exact decoration surface height (`window_h + bleed.top + bleed.bottom`).
        height: u32,
        /// Outward bleed beyond the client rectangle.
        bleed: BleedInsets,
        /// Content hash uniquely identifying the rendered pixels (including dimensions & phase).
        cache_key: u64,
    },
}

impl RenderMode {
    /// Returns the render target pixel dimensions `(width, height)` required for Rune drawing.
    #[must_use]
    pub const fn target_size(self) -> (u32, u32) {
        match self {
            Self::NineSlice {
                patch_width,
                patch_height,
                ..
            } => (patch_width, patch_height),
            Self::FullFrame { width, height, .. } => (width, height),
        }
    }

    /// Returns the outward bleed insets around the client rectangle.
    #[must_use]
    pub const fn bleed(self) -> BleedInsets {
        match self {
            Self::NineSlice { bleed, .. } | Self::FullFrame { bleed, .. } => bleed,
        }
    }

    /// Returns the deterministic 64-bit content cache key for skipping redundant GPU draws.
    #[must_use]
    pub const fn cache_key(self) -> u64 {
        match self {
            Self::NineSlice { cache_key, .. } | Self::FullFrame { cache_key, .. } => cache_key,
        }
    }
}

/// Compiled Rune draw payload for one decoration pass (`Underlay` or `Overlay`).
#[derive(Debug, Clone)]
pub struct CompiledPass {
    /// Target pass (`Underlay` or `Overlay`).
    pub pass: DecorationPass,
    /// Stage A allocation & compositing mode (`NineSlice` or `FullFrame`).
    pub mode: RenderMode,
    /// Direct 128-byte Rune GPU instances ready for `Renderer::prepare_lists`.
    pub instances: Vec<Instance>,
    /// Optional inline gradient-ring shader payloads referenced by `KIND_EFFECT` instances.
    pub gradient_effects: Vec<GradientRingEffect>,
}

/// Complete compiled decoration output for one window on the current frame.
#[derive(Debug, Clone)]
pub struct CompiledWindowDecoration {
    /// Corner radii `[tl, tr, br, bl]` to apply to the client surface itself in GLES / Vulkan.
    pub client_radii: [f32; 4],
    /// Whether corner rounding uses continuous squircle corners.
    pub continuous_corners: bool,
    /// Optional underlay pass (drop shadows + outer glows).
    pub underlay: Option<CompiledPass>,
    /// Optional overlay pass (borders + inner rim glow).
    pub overlay: Option<CompiledPass>,
}

impl CompiledWindowDecoration {
    /// Empty no-op decoration (used for fullscreen or `enabled = false` windows).
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            client_radii: [0.0; 4],
            continuous_corners: false,
            underlay: None,
            overlay: None,
        }
    }
}

/// Compiles `resolved` for a window of pixel size `(window_w, window_h)` at animation clock
/// `elapsed_secs` (with `animations_enabled` gating continuous animation phase).
#[must_use]
pub fn compile_window_decoration(
    resolved: &ResolvedDecoration,
    window_w: u32,
    window_h: u32,
    elapsed_secs: f32,
    animations_enabled: bool,
) -> CompiledWindowDecoration {
    if !resolved.enabled || window_w == 0 || window_h == 0 {
        return CompiledWindowDecoration::empty();
    }

    let time = if animations_enabled {
        elapsed_secs
    } else {
        0.0
    };
    let half_min = (window_w.min(window_h) as f32) * 0.5;
    let client_radii = resolved.radii.map(|r| r.clamp(0.0, half_min));

    let underlay = if resolved.has_underlay() {
        Some(compile_underlay(
            resolved,
            client_radii,
            window_w,
            window_h,
            time,
        ))
    } else {
        None
    };

    let overlay = if resolved.has_overlay() {
        Some(compile_overlay(
            resolved,
            client_radii,
            window_w,
            window_h,
            time,
        ))
    } else {
        None
    };

    CompiledWindowDecoration {
        client_radii,
        continuous_corners: resolved.continuous_corners,
        underlay,
        overlay,
    }
}

fn compile_underlay(
    resolved: &ResolvedDecoration,
    client_radii: [f32; 4],
    window_w: u32,
    window_h: u32,
    time: f32,
) -> CompiledPass {
    let bleed = resolved.underlay_bleed();
    let max_r = max_radius(client_radii);

    // Minimum interior corner reach where the 2D corner Gaussian + rounded corner live.
    let mut corner_in = max_r.ceil() as u32;
    for s in &resolved.shadows {
        if s.opacity > 1e-4 {
            let reach = (s.blur * 1.5 + s.spread.abs() + s.x.abs().max(s.y.abs())).ceil() as u32;
            corner_in = corner_in.max(max_r.ceil() as u32 + reach.min(48));
        }
    }
    for g in &resolved.glows {
        if g.placement == GlowPlacement::Outer && g.opacity > 1e-4 {
            let reach = (g.blur * 1.5 + g.spread.abs() + g.x.abs().max(g.y.abs())).ceil() as u32;
            corner_in = corner_in.max(max_r.ceil() as u32 + reach.min(48));
        }
    }
    let inner_margin = corner_in.clamp(2, 64);

    // Only use 9-slice when every shadow/glow punches out the interior (or window is wide enough
    // that the 8 edge/corner quads don't overlap) AND all shadows/glows are punch_out = true.
    let all_punch_out = resolved
        .shadows
        .iter()
        .all(|s| s.opacity <= 1e-4 || s.punch_out);
    let can_nine_slice =
        all_punch_out && window_w >= inner_margin * 2 + 4 && window_h >= inner_margin * 2 + 4;

    let (sim_w, sim_h, mode_template) = if can_nine_slice {
        // Canonical synthetic window size with a 4px invariant straight middle span.
        let sw = inner_margin * 2 + 4;
        let sh = inner_margin * 2 + 4;
        let pw = (sw + bleed.left + bleed.right).max(1);
        let ph = (sh + bleed.top + bleed.bottom).max(1);
        let slice_left = bleed.left + inner_margin;
        let slice_top = bleed.top + inner_margin;
        let slice_right = bleed.right + inner_margin;
        let slice_bottom = bleed.bottom + inner_margin;
        (
            sw,
            sh,
            RenderMode::NineSlice {
                patch_width: pw,
                patch_height: ph,
                slice_left,
                slice_top,
                slice_right,
                slice_bottom,
                bleed,
                cache_key: 0,
            },
        )
    } else {
        let fw = (window_w + bleed.left + bleed.right).max(1);
        let fh = (window_h + bleed.top + bleed.bottom).max(1);
        (
            window_w,
            window_h,
            RenderMode::FullFrame {
                width: fw,
                height: fh,
                bleed,
                cache_key: 0,
            },
        )
    };

    let win_rect = [
        bleed.left as f32,
        bleed.top as f32,
        sim_w as f32,
        sim_h as f32,
    ];
    let mut instances = Vec::with_capacity(resolved.shadows.len() + resolved.glows.len());

    // Shadows first (furthest behind), then outer glows layered above shadows.
    for shadow in &resolved.shadows {
        if shadow.opacity > 1e-4 {
            push_shadow_instance(
                &mut instances,
                win_rect,
                client_radii,
                resolved.continuous_corners,
                shadow,
            );
        }
    }
    for glow in &resolved.glows {
        if glow.placement == GlowPlacement::Outer && glow.opacity > 1e-4 {
            let eff_opacity = effective_glow_opacity(glow, time);
            if eff_opacity > 1e-4 {
                let as_shadow = ResolvedShadowLayer {
                    x: glow.x,
                    y: glow.y,
                    blur: glow.blur,
                    spread: glow.spread,
                    color: glow.color,
                    opacity: eff_opacity,
                    punch_out: true,
                };
                push_shadow_instance(
                    &mut instances,
                    win_rect,
                    client_radii,
                    resolved.continuous_corners,
                    &as_shadow,
                );
            }
        }
    }

    let key = hash_compiled_pass(DecorationPass::Underlay, mode_template, &instances, &[]);
    let mode = with_cache_key(mode_template, key);

    CompiledPass {
        pass: DecorationPass::Underlay,
        mode,
        instances,
        gradient_effects: Vec::new(),
    }
}

fn compile_overlay(
    resolved: &ResolvedDecoration,
    client_radii: [f32; 4],
    window_w: u32,
    window_h: u32,
    time: f32,
) -> CompiledPass {
    let bleed = resolved.overlay_bleed();
    let max_r = max_radius(client_radii);

    let all_solid_undashed = resolved.borders.iter().all(|b| {
        b.opacity <= 1e-4 || (matches!(b.paint, ResolvedBorderPaint::Solid(_)) && b.dash.is_none())
    });

    let mut inner_margin = max_r.ceil() as u32 + 2;
    for b in &resolved.borders {
        if b.opacity > 1e-4 {
            let inset_reach = (b.max_width() + b.inset.max(0.0)).ceil() as u32;
            inner_margin = inner_margin.max(max_r.ceil() as u32 + inset_reach + 2);
        }
    }
    for g in &resolved.glows {
        if g.placement == GlowPlacement::Inner && g.opacity > 1e-4 {
            let reach = (g.blur * 1.5 + g.spread.max(0.0) + g.x.abs().max(g.y.abs())).ceil() as u32;
            inner_margin = inner_margin.max(max_r.ceil() as u32 + reach.min(48) + 2);
        }
    }
    let inner_margin = inner_margin.clamp(4, 64);

    let can_nine_slice =
        all_solid_undashed && window_w >= inner_margin * 2 + 4 && window_h >= inner_margin * 2 + 4;

    let (sim_w, sim_h, mode_template) = if can_nine_slice {
        let sw = inner_margin * 2 + 4;
        let sh = inner_margin * 2 + 4;
        let pw = (sw + bleed.left + bleed.right).max(1);
        let ph = (sh + bleed.top + bleed.bottom).max(1);
        let slice_left = bleed.left + inner_margin;
        let slice_top = bleed.top + inner_margin;
        let slice_right = bleed.right + inner_margin;
        let slice_bottom = bleed.bottom + inner_margin;
        (
            sw,
            sh,
            RenderMode::NineSlice {
                patch_width: pw,
                patch_height: ph,
                slice_left,
                slice_top,
                slice_right,
                slice_bottom,
                bleed,
                cache_key: 0,
            },
        )
    } else {
        let fw = (window_w + bleed.left + bleed.right).max(1);
        let fh = (window_h + bleed.top + bleed.bottom).max(1);
        (
            window_w,
            window_h,
            RenderMode::FullFrame {
                width: fw,
                height: fh,
                bleed,
                cache_key: 0,
            },
        )
    };

    let win_rect = [
        bleed.left as f32,
        bleed.top as f32,
        sim_w as f32,
        sim_h as f32,
    ];
    let mut instances = Vec::with_capacity(resolved.borders.len() + resolved.glows.len());
    let mut gradient_effects = Vec::new();

    // Inner glows first (just inside client edge), then borders layered cleanly over edges.
    for glow in &resolved.glows {
        if glow.placement == GlowPlacement::Inner && glow.opacity > 1e-4 {
            let eff_opacity = effective_glow_opacity(glow, time);
            if eff_opacity > 1e-4 {
                push_inset_glow_instance(
                    &mut instances,
                    win_rect,
                    client_radii,
                    resolved.continuous_corners,
                    glow,
                    eff_opacity,
                );
            }
        }
    }

    for border in &resolved.borders {
        if border.opacity > 1e-4 && border.max_width() > 0.01 {
            push_border_instance(
                &mut instances,
                &mut gradient_effects,
                win_rect,
                client_radii,
                resolved.continuous_corners,
                border,
                time,
            );
        }
    }

    let key = hash_compiled_pass(
        DecorationPass::Overlay,
        mode_template,
        &instances,
        &gradient_effects,
    );
    let mode = with_cache_key(mode_template, key);

    CompiledPass {
        pass: DecorationPass::Overlay,
        mode,
        instances,
        gradient_effects,
    }
}

fn push_shadow_instance(
    out: &mut Vec<Instance>,
    win_rect: [f32; 4],
    client_radii: [f32; 4],
    continuous: bool,
    shadow: &ResolvedShadowLayer,
) {
    let [x, y, w, h] = win_rect;
    let sp = shadow.spread;
    let dx = shadow.x - sp;
    let dy = shadow.y - sp;
    let rect = [x + dx, y + dy, w + 2.0 * sp, h + 2.0 * sp];
    if rect[2] <= 0.0 || rect[3] <= 0.0 {
        return;
    }

    let sradii = client_radii.map(|r| if r > 0.0 { (r + sp).max(0.0) } else { 0.0 });
    let fill = shadow.color.premul_srgb(shadow.opacity);
    let sigma = (shadow.blur * 0.5).max(0.5);

    let (radii, uv) = if shadow.punch_out {
        let avg_hole_r = max_radius(client_radii);
        let hole_r = if continuous && avg_hole_r > 0.0 {
            -avg_hole_r
        } else {
            avg_hole_r
        };
        ([sradii[0], sradii[1], sradii[2], hole_r], [-dx, -dy, w, h])
    } else {
        (sradii, [0.0; 4])
    };

    out.push(Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, sigma, 1.0],
        uv,
        clip: NO_CLIP,
        fade: [0; 4],
    });
}

fn push_inset_glow_instance(
    out: &mut Vec<Instance>,
    win_rect: [f32; 4],
    client_radii: [f32; 4],
    continuous: bool,
    glow: &ResolvedGlowLayer,
    eff_opacity: f32,
) {
    let signed_radii = signed_corner_radii(client_radii, continuous);
    let fill = glow.color.premul_srgb(eff_opacity);
    let sigma = if glow.blur > 0.0 {
        (glow.blur * 0.5).max(0.5)
    } else {
        0.0
    };
    out.push(Instance {
        rect: win_rect,
        radii: signed_radii,
        fill,
        border: [0.0; 4],
        params: [glow.spread, KIND_INSET, sigma, 1.0],
        uv: [glow.x, glow.y, 0.0, 0.0],
        clip: NO_CLIP,
        fade: [0; 4],
    });
}

fn push_border_instance(
    out: &mut Vec<Instance>,
    gradient_effects: &mut Vec<GradientRingEffect>,
    win_rect: [f32; 4],
    client_radii: [f32; 4],
    continuous: bool,
    border: &ResolvedBorderLayer,
    time: f32,
) {
    let [x, y, w, h] = win_rect;
    let [t, r, b, l] = border.widths;
    let factor = match border.placement {
        BorderPlacement::Outside => 1.0,
        BorderPlacement::Center => 0.5,
        BorderPlacement::Inside => 0.0,
    };
    let ex_l = l * factor - border.inset;
    let ex_t = t * factor - border.inset;
    let ex_r = r * factor - border.inset;
    let ex_b = b * factor - border.inset;

    let rect = [
        x - ex_l,
        y - ex_t,
        (w + ex_l + ex_r).max(1.0),
        (h + ex_t + ex_b).max(1.0),
    ];

    // Concentric outer corner radii matching the expanded border box cleanly.
    let outer_radii = [
        grow_corner_radius(client_radii[0], ex_t.max(ex_l)),
        grow_corner_radius(client_radii[1], ex_t.max(ex_r)),
        grow_corner_radius(client_radii[2], ex_b.max(ex_r)),
        grow_corner_radius(client_radii[3], ex_b.max(ex_l)),
    ];
    let signed_radii = signed_corner_radii(outer_radii, continuous);
    let max_bw = border.max_width();

    // Dashed border ring (native Rune KIND_DASHED with optional vertical gradient).
    if let Some(dash) = border.dash {
        let (top_c, bot_c) = match &border.paint {
            ResolvedBorderPaint::Solid(c) => {
                let p = c.premul_srgb(border.opacity);
                (p, p)
            }
            ResolvedBorderPaint::Gradient { stops, .. } => {
                let first = stops
                    .first()
                    .map_or(Color::WHITE, |s| s.color)
                    .premul_srgb(border.opacity);
                let last = stops
                    .last()
                    .map_or(Color::WHITE, |s| s.color)
                    .premul_srgb(border.opacity);
                (first, last)
            }
        };
        let period = (dash.dash + dash.gap).max(2.0);
        let phase = (dash.phase + dash.speed * time).rem_euclid(period);
        out.push(Instance {
            rect,
            radii: signed_radii,
            fill: top_c,
            border: bot_c,
            params: [max_bw, KIND_DASHED, 0.5, 1.0],
            uv: [dash.dash, dash.gap, phase, 0.0],
            clip: NO_CLIP,
            fade: [0; 4],
        });
        return;
    }

    match &border.paint {
        ResolvedBorderPaint::Solid(color) => {
            let edge = color.premul_srgb(border.opacity);
            let uv = if border.is_uniform_width() {
                [0.0; 4]
            } else {
                border.widths
            };
            out.push(Instance {
                rect,
                radii: signed_radii,
                fill: [0.0; 4],
                border: edge,
                params: [max_bw, KIND_RECT, 0.5, border.opacity.max(1e-4)],
                uv,
                clip: NO_CLIP,
                fade: [0; 4],
            });
        }
        ResolvedBorderPaint::Gradient {
            kind,
            angle_deg,
            speed_deg_per_sec,
            stops,
        } => {
            let eff_deg = (*angle_deg + *speed_deg_per_sec * time).rem_euclid(360.0);
            let is_pure_vertical_2stop = *kind == GradientKind::Linear
                && stops.len() == 2
                && border.is_uniform_width()
                && ((eff_deg - 90.0).abs() < 0.25 || (eff_deg - 270.0).abs() < 0.25);

            if is_pure_vertical_2stop {
                let (top_c, bot_c) = if (eff_deg - 90.0).abs() < 0.25 {
                    (stops[0].color, stops[1].color)
                } else {
                    (stops[1].color, stops[0].color)
                };
                out.push(Instance {
                    rect,
                    radii: signed_radii,
                    fill: [0.0; 4],
                    border: top_c.premul_srgb(border.opacity),
                    params: [max_bw, KIND_GRADIENT, 0.5, border.opacity.max(1e-4)],
                    uv: bot_c.premul_srgb(border.opacity),
                    clip: NO_CLIP,
                    fade: [0; 4],
                });
            } else {
                // Multi-stop, angled linear, or conic gradient ring -> inline KIND_EFFECT slot.
                let effect_idx = gradient_effects.len() as u32;
                let mut packed_stops = [(0.0_f32, [0.0_f32; 4]); MAX_DECORATION_GRADIENT_STOPS];
                let count = stops.len().min(MAX_DECORATION_GRADIENT_STOPS);
                for (dst, src) in packed_stops.iter_mut().zip(stops.iter().take(count)) {
                    *dst = (src.pos, src.color.premul_srgb(border.opacity));
                }
                gradient_effects.push(GradientRingEffect {
                    rect,
                    radii: signed_radii,
                    widths: border.widths,
                    kind: *kind,
                    angle_rad: eff_deg.to_radians(),
                    stop_count: count as u32,
                    stops: packed_stops,
                });

                let mark_lo = (effect_idx & 0xffff) as f32;
                let mark_hi = ((effect_idx >> 16) & 0xffff) as f32;
                out.push(Instance {
                    rect,
                    radii: signed_radii,
                    fill: [0.0, 0.0, 0.0, 1.0],
                    border: [mark_lo, mark_hi, 0.0, 0.0],
                    params: [0.0, KIND_EFFECT, 0.0, 1.0],
                    uv: [0.0; 4],
                    clip: NO_CLIP,
                    fade: [0; 4],
                });
            }
        }
    }
}

fn effective_glow_opacity(glow: &ResolvedGlowLayer, time: f32) -> f32 {
    if let Some(pulse) = glow.pulse {
        let phase = (time / pulse.period_secs.max(0.2)) * TAU;
        let wave = 0.5 - 0.5 * phase.cos();
        (pulse.min_opacity + (pulse.max_opacity - pulse.min_opacity) * wave).clamp(0.0, 1.0)
    } else {
        glow.opacity
    }
}

fn grow_corner_radius(inner_r: f32, expansion: f32) -> f32 {
    if inner_r > 0.0 {
        (inner_r + expansion).max(0.0)
    } else if expansion > 0.0 {
        // Keep sharp inner corners sharp on outside borders unless corner radius > 0.
        0.0
    } else {
        0.0
    }
}

fn signed_corner_radii(radii: [f32; 4], continuous: bool) -> [f32; 4] {
    if continuous {
        radii.map(|r| if r > 0.0 { -r } else { 0.0 })
    } else {
        radii
    }
}

fn max_radius(radii: [f32; 4]) -> f32 {
    radii[0].max(radii[1]).max(radii[2]).max(radii[3]).max(0.0)
}

const fn with_cache_key(mode: RenderMode, cache_key: u64) -> RenderMode {
    match mode {
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            ..
        } => RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            cache_key,
        },
        RenderMode::FullFrame {
            width,
            height,
            bleed,
            ..
        } => RenderMode::FullFrame {
            width,
            height,
            bleed,
            cache_key,
        },
    }
}

fn hash_compiled_pass(
    pass: DecorationPass,
    mode: RenderMode,
    instances: &[Instance],
    gradient_effects: &[GradientRingEffect],
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix_bytes = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let mix_u32 = |h: &mut u64, v: u32| mix_bytes(h, &v.to_le_bytes());
    let mix_f32 = |h: &mut u64, v: f32| {
        let bits = if v == 0.0 { 0u32 } else { v.to_bits() };
        mix_u32(h, bits);
    };

    mix_u32(&mut h, pass as u32);
    let (tw, th) = mode.target_size();
    mix_u32(&mut h, tw);
    mix_u32(&mut h, th);
    mix_u32(
        &mut h,
        match mode {
            RenderMode::NineSlice { .. } => 1,
            RenderMode::FullFrame { .. } => 2,
        },
    );

    let inst_bytes: &[u8] = bytemuck::cast_slice(instances);
    mix_bytes(&mut h, inst_bytes);

    for eff in gradient_effects {
        for v in eff.rect {
            mix_f32(&mut h, v);
        }
        for v in eff.radii {
            mix_f32(&mut h, v);
        }
        for v in eff.widths {
            mix_f32(&mut h, v);
        }
        mix_u32(&mut h, eff.kind as u32);
        mix_f32(&mut h, eff.angle_rad);
        mix_u32(&mut h, eff.stop_count);
        for (pos, rgba) in eff.stops.iter().take(eff.stop_count as usize) {
            mix_f32(&mut h, *pos);
            for c in rgba {
                mix_f32(&mut h, *c);
            }
        }
    }

    h
}
