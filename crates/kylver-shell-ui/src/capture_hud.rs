// SPDX-License-Identifier: MIT

use crate::lock_screen::linear_contrast_ratio;
use kylver_kit::look::KylverLook;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    CAPTURE_HUD_SURFACE_ID, ComponentHost, ShellComponent, SurfaceContext, SurfaceSpec,
};
use rune::{Color, Cx, El, el};

pub const CAPTURE_HUD_SLICES: [ServiceSlice; 2] = [ServiceSlice::Capture, ServiceSlice::Theme];

const HALO_THICKNESS: f32 = 2.0;
const OUTLINE_THICKNESS: f32 = 2.0;
const BRACKET_EXTRA: f32 = 3.0;
const BRACKET_LEN: f32 = 26.0;
const MIN_CONTRAST: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct HudRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl HudRect {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    const fn from_edges(edges: Edges4) -> Self {
        Self {
            x: edges.left,
            y: edges.top,
            w: (edges.right - edges.left).max(0.0),
            h: (edges.bottom - edges.top).max(0.0),
        }
    }

    fn is_visible(self) -> bool {
        self.w > 0.0 && self.h > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Edges4 {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Edges4 {
    fn expand(self, delta: Self) -> Self {
        Self {
            left: self.left - delta.left,
            top: self.top - delta.top,
            right: self.right + delta.right,
            bottom: self.bottom + delta.bottom,
        }
    }

    fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct EdgeBand {
    halo: f32,
    outline: f32,
    extra: f32,
}

#[derive(Clone, Copy, Debug)]
struct BandSpec {
    target: EdgeBand,
    scale: f32,
}

impl BandSpec {
    fn new(scale: f32) -> Self {
        Self {
            target: EdgeBand {
                halo: snap_px(HALO_THICKNESS, scale),
                outline: snap_px(OUTLINE_THICKNESS, scale),
                extra: snap_px(BRACKET_EXTRA, scale),
            },
            scale,
        }
    }

    fn allocate(self, space: f32) -> EdgeBand {
        let available = (space * self.scale).floor().max(0.0) / self.scale;
        if available <= 0.0 {
            return EdgeBand::default();
        }
        let target = self.target;
        if available >= target.halo + target.outline {
            let extra = target
                .extra
                .min((available - target.halo - target.outline).max(0.0));
            return EdgeBand {
                halo: target.halo,
                outline: target.outline,
                extra,
            };
        }
        // Keep at least one physical pixel for the inner halo when space is tight.
        let one_px = 1.0 / self.scale;
        let outline = (available - one_px).max(0.0).min(target.outline);
        let halo = (available - outline).min(target.halo);
        EdgeBand {
            halo,
            outline,
            extra: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HudEdges {
    left: EdgeBand,
    top: EdgeBand,
    right: EdgeBand,
    bottom: EdgeBand,
}

impl HudEdges {
    fn allocate(inner: Edges4, viewport: (f32, f32), spec: BandSpec) -> Self {
        Self {
            left: spec.allocate(inner.left),
            top: spec.allocate(inner.top),
            right: spec.allocate(viewport.0 - inner.right),
            bottom: spec.allocate(viewport.1 - inner.bottom),
        }
    }

    fn map(self, pick: impl Fn(EdgeBand) -> f32) -> Edges4 {
        Edges4 {
            left: pick(self.left),
            top: pick(self.top),
            right: pick(self.right),
            bottom: pick(self.bottom),
        }
    }
}

struct RingSpec<'a> {
    key: &'static str,
    prefix: &'static str,
    bounds: HudRect,
    bars: &'a [(&'static str, HudRect); 4],
    color: Color,
}

#[derive(Clone, Debug, PartialEq)]
struct HudFrame {
    halo_bounds: HudRect,
    outline_bounds: HudRect,
    halo_bars: [(&'static str, HudRect); 4],
    outline_bars: [(&'static str, HudRect); 4],
    bracket_bars: [(&'static str, HudRect); 8],
}

#[derive(Debug, Default)]
pub struct CaptureHudSurface;

impl CaptureHudSurface {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[must_use]
    pub const fn panel_id() -> &'static str {
        CAPTURE_HUD_SURFACE_ID
    }
}

impl ShellComponent for CaptureHudSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::capture_hud()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &CAPTURE_HUD_SLICES
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let (vw, vh) = ctx.logical_size;
        let status = &ctx.snapshot.capture.status;
        if !status.recording {
            return el().key("capture-hud-empty").w(vw).h(vh).instant_changes();
        }

        let region = status
            .region
            .unwrap_or([0, 0, vw.round() as i32, vh.round() as i32]);
        let Some(frame) = compute_hud_frame(region, (vw, vh), ctx.scale) else {
            return el().key("capture-hud-root").w(vw).h(vh).instant_changes();
        };

        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
        let (danger, halo) = hud_colors(&look);

        let mut root = el()
            .key("capture-hud-root")
            .w(vw)
            .h(vh)
            .instant_changes()
            .child(ring_layer(RingSpec {
                key: "capture-hud-halo",
                prefix: "halo",
                bounds: frame.halo_bounds,
                bars: &frame.halo_bars,
                color: halo,
            }))
            .child(ring_layer(RingSpec {
                key: "capture-hud-outline",
                prefix: "outline",
                bounds: frame.outline_bounds,
                bars: &frame.outline_bars,
                color: danger,
            }));

        for (tag, rect) in frame.bracket_bars {
            if rect.is_visible() {
                root = root.child(hud_bar(format!("capture-hud-{tag}"), rect, danger));
            }
        }
        root
    }
}

fn opaque(color: Color) -> Color {
    Color { a: 1.0, ..color }
}

fn hud_colors(look: &KylverLook) -> (Color, Color) {
    let danger = opaque(look.border_danger);
    let halo = contrasting_halo(look, danger);
    (danger, halo)
}

fn contrasting_halo(look: &KylverLook, danger: Color) -> Color {
    let candidates = [
        opaque(look.bg_scrim),
        opaque(look.bg_raised),
        opaque(look.text_strong),
        opaque(look.bg_base),
    ];
    if linear_contrast_ratio(danger, candidates[0]) >= MIN_CONTRAST {
        return candidates[0];
    }
    let best = candidates
        .into_iter()
        .max_by(|a, b| {
            linear_contrast_ratio(danger, *a).total_cmp(&linear_contrast_ratio(danger, *b))
        })
        .unwrap_or(Color::BLACK);
    if linear_contrast_ratio(danger, best) >= MIN_CONTRAST {
        return best;
    }
    if linear_contrast_ratio(danger, Color::BLACK) >= linear_contrast_ratio(danger, Color::WHITE) {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

fn normalize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn snap_px(logical: f32, scale: f32) -> f32 {
    (logical * scale).round().max(1.0) / scale
}

fn is_valid_viewport((vw, vh): (f32, f32)) -> bool {
    vw > 0.0 && vh > 0.0
}

fn overlaps_viewport(region: Edges4, (vw, vh): (f32, f32)) -> bool {
    let inside_x = region.left < vw && region.right > 0.0;
    let inside_y = region.top < vh && region.bottom > 0.0;
    inside_x && inside_y
}

fn snap_inner_edges(
    [rx, ry, rw, rh]: [i32; 4],
    viewport: (f32, f32),
    scale: f32,
) -> Option<Edges4> {
    if !is_valid_viewport(viewport) {
        return None;
    }
    if rw <= 0 || rh <= 0 {
        return None;
    }
    let raw = Edges4 {
        left: rx as f32,
        top: ry as f32,
        right: (rx + rw) as f32,
        bottom: (ry + rh) as f32,
    };
    if !overlaps_viewport(raw, viewport) {
        return None;
    }
    // Snap inner edges outward to physical pixels so AA never leaks into the capture buffer.
    let left = ((raw.left * scale).floor() / scale).clamp(0.0, viewport.0);
    let top = ((raw.top * scale).floor() / scale).clamp(0.0, viewport.1);
    Some(Edges4 {
        left,
        top,
        right: ((raw.right * scale).ceil() / scale).clamp(left, viewport.0),
        bottom: ((raw.bottom * scale).ceil() / scale).clamp(top, viewport.1),
    })
}

fn compute_hud_frame(region: [i32; 4], viewport: (f32, f32), scale: f32) -> Option<HudFrame> {
    let s = normalize_scale(scale);
    let inner = snap_inner_edges(region, viewport, s)?;
    let edges = HudEdges::allocate(inner, viewport, BandSpec::new(s));

    let halo_t = edges.map(|e| e.halo);
    let outline_t = edges.map(|e| e.outline);
    let extra_t = edges.map(|e| e.extra);

    let halo = inner.expand(halo_t);
    let outline = halo.expand(outline_t);
    let bracket = outline.expand(extra_t);

    Some(HudFrame {
        halo_bounds: HudRect::from_edges(halo),
        outline_bounds: HudRect::from_edges(outline),
        halo_bars: ring_bars(inner, halo, halo_t),
        outline_bars: ring_bars(halo, outline, outline_t),
        bracket_bars: bracket_bars(bracket, edges),
    })
}

fn ring_bars(inner: Edges4, outer: Edges4, thickness: Edges4) -> [(&'static str, HudRect); 4] {
    let outer_w = outer.width();
    let inner_h = inner.height();
    [
        (
            "top",
            HudRect::new(outer.left, outer.top, outer_w, thickness.top),
        ),
        (
            "bottom",
            HudRect::new(outer.left, inner.bottom, outer_w, thickness.bottom),
        ),
        (
            "left",
            HudRect::new(outer.left, inner.top, thickness.left, inner_h),
        ),
        (
            "right",
            HudRect::new(inner.right, inner.top, thickness.right, inner_h),
        ),
    ]
}

fn bracket_bars(outer: Edges4, edges: HudEdges) -> [(&'static str, HudRect); 8] {
    let arm_w = BRACKET_LEN.min(outer.width() * 0.4);
    let arm_h = BRACKET_LEN.min(outer.height() * 0.4);
    let bt_l = edges.left.outline + edges.left.extra;
    let bt_t = edges.top.outline + edges.top.extra;
    let bt_r = edges.right.outline + edges.right.extra;
    let bt_b = edges.bottom.outline + edges.bottom.extra;

    [
        ("tl-h", HudRect::new(outer.left, outer.top, arm_w, bt_t)),
        (
            "tl-v",
            HudRect::new(outer.left, outer.top + bt_t, bt_l, (arm_h - bt_t).max(0.0)),
        ),
        (
            "tr-h",
            HudRect::new(outer.right - arm_w, outer.top, arm_w, bt_t),
        ),
        (
            "tr-v",
            HudRect::new(
                outer.right - bt_r,
                outer.top + bt_t,
                bt_r,
                (arm_h - bt_t).max(0.0),
            ),
        ),
        (
            "bl-h",
            HudRect::new(outer.left, outer.bottom - bt_b, arm_w, bt_b),
        ),
        (
            "bl-v",
            HudRect::new(
                outer.left,
                outer.bottom - arm_h,
                bt_l,
                (arm_h - bt_b).max(0.0),
            ),
        ),
        (
            "br-h",
            HudRect::new(outer.right - arm_w, outer.bottom - bt_b, arm_w, bt_b),
        ),
        (
            "br-v",
            HudRect::new(
                outer.right - bt_r,
                outer.bottom - arm_h,
                bt_r,
                (arm_h - bt_b).max(0.0),
            ),
        ),
    ]
}

fn ring_layer(spec: RingSpec<'_>) -> El {
    let mut layer = el()
        .key(spec.key)
        .absolute(spec.bounds.x, spec.bounds.y)
        .w(spec.bounds.w)
        .h(spec.bounds.h)
        .instant_changes();
    for &(tag, rect) in spec.bars {
        if rect.is_visible() {
            let local = HudRect::new(
                rect.x - spec.bounds.x,
                rect.y - spec.bounds.y,
                rect.w,
                rect.h,
            );
            layer = layer.child(hud_bar(
                format!("capture-hud-{}-{tag}", spec.prefix),
                local,
                spec.color,
            ));
        }
    }
    layer
}

fn hud_bar(key: String, rect: HudRect, color: Color) -> El {
    el().key(key)
        .absolute(rect.x, rect.y)
        .w(rect.w)
        .h(rect.h)
        .fill(color)
        .instant_changes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_tokens::preset_by_name;

    fn rect_overlaps(a: HudRect, b: HudRect) -> bool {
        let eps = 1e-4;
        a.x < b.x + b.w - eps
            && a.x + a.w > b.x + eps
            && a.y < b.y + b.h - eps
            && a.y + a.h > b.y + eps
    }

    fn all_visible_bars(frame: &HudFrame) -> Vec<(&'static str, HudRect)> {
        frame
            .halo_bars
            .into_iter()
            .chain(frame.outline_bars)
            .chain(frame.bracket_bars)
            .filter(|(_, r)| r.is_visible())
            .collect()
    }

    fn assert_strictly_outside(frame: &HudFrame, region: [i32; 4], viewport: (f32, f32)) {
        let cap = HudRect::new(
            region[0] as f32,
            region[1] as f32,
            region[2] as f32,
            region[3] as f32,
        );
        let (vw, vh) = viewport;
        for (name, bar) in all_visible_bars(frame) {
            assert!(
                !rect_overlaps(bar, cap),
                "{name} {bar:?} overlaps captured region {cap:?}"
            );
            assert!(
                bar.x >= -1e-4
                    && bar.y >= -1e-4
                    && bar.x + bar.w <= vw + 1e-4
                    && bar.y + bar.h <= vh + 1e-4,
                "{name} {bar:?} escapes viewport {viewport:?}"
            );
        }
    }

    #[test]
    fn standard_region_places_double_stroke_and_brackets_outside_capture() {
        let region = [120, 96, 1120, 680];
        let viewport = (1440.0, 900.0);
        let frame = compute_hud_frame(region, viewport, 1.0).expect("frame");
        assert_strictly_outside(&frame, region, viewport);
        assert_eq!(frame.halo_bounds, HudRect::new(118.0, 94.0, 1124.0, 684.0));
        assert_eq!(
            frame.outline_bounds,
            HudRect::new(116.0, 92.0, 1128.0, 688.0)
        );
        assert_eq!(all_visible_bars(&frame).len(), 16);
    }

    #[test]
    fn edge_clamped_and_narrow_regions_never_overlap_capture() {
        let cases = [
            ([0, 0, 1440, 900], (1440.0, 900.0), 1.0),
            ([0, 96, 1120, 680], (1440.0, 900.0), 1.0),
            ([120, 0, 1120, 680], (1440.0, 900.0), 1.0),
            ([3, 2, 1120, 680], (1124.0, 683.0), 1.0),
            ([1, 1, 12, 12], (14.0, 14.0), 1.0),
            ([120, 96, 1120, 680], (1440.0, 900.0), 1.25),
            ([121, 97, 500, 300], (800.0, 600.0), 1.25),
            ([120, 96, 1120, 680], (1440.0, 900.0), 2.0),
            ([100, 50, 2000, 400], (320.0, 240.0), 1.0),
            ([-10, 50, 200, 150], (320.0, 240.0), 1.0),
        ];
        for (region, viewport, scale) in cases {
            let frame = compute_hud_frame(region, viewport, scale).expect("frame");
            assert_strictly_outside(&frame, region, viewport);
        }
    }

    #[test]
    fn fullscreen_region_emits_zero_visible_bars() {
        let frame = compute_hud_frame([0, 0, 1440, 900], (1440.0, 900.0), 1.0).expect("frame");
        assert!(all_visible_bars(&frame).is_empty());
    }

    #[test]
    fn fractional_scale_keeps_boundary_off_captured_physical_pixels() {
        let region = [121, 97, 500, 301];
        let viewport = (800.0, 600.0);
        let scale = 1.25;
        let frame = compute_hud_frame(region, viewport, scale).expect("frame");
        assert_strictly_outside(&frame, region, viewport);
        let cap_left_px = region[0] as f32 * scale;
        let cap_top_px = region[1] as f32 * scale;
        let cap_right_px = (region[0] + region[2]) as f32 * scale;
        let cap_bottom_px = (region[1] + region[3]) as f32 * scale;
        for (name, bar) in all_visible_bars(&frame) {
            let x0 = bar.x * scale;
            let y0 = bar.y * scale;
            let x1 = (bar.x + bar.w) * scale;
            let y1 = (bar.y + bar.h) * scale;
            assert!(
                x1 <= cap_left_px.floor() + 1e-3
                    || x0 >= cap_right_px.ceil() - 1e-3
                    || y1 <= cap_top_px.floor() + 1e-3
                    || y0 >= cap_bottom_px.ceil() - 1e-3,
                "{name} touches captured physical pixel at scale {scale}: [{x0}, {y0}, {x1}, {y1}]"
            );
        }
    }

    #[test]
    fn double_stroke_meets_non_text_contrast_across_backgrounds_and_themes() {
        let backgrounds = [
            ("white", Color::srgb(0xffffff)),
            ("light", Color::srgb(0xf5f7fa)),
            ("dark-111827", Color::srgb(0x111827)),
            ("dark-0f1720", Color::srgb(0x0f1720)),
            ("dark-1f2a36", Color::srgb(0x1f2a36)),
            ("mid-gray", Color::srgb(0x777777)),
            ("arctic-danger", Color::srgb(0xe47f84)),
            ("light-danger", Color::srgb(0xdc2626)),
        ];
        for preset in [
            "kylver",
            "kylver-light",
            "tokyo-night",
            "catppuccin-mocha",
            "nord",
            "gruvbox-dark",
        ] {
            let tokens = preset_by_name(preset).expect("preset");
            let look = KylverLook::from_tokens(&tokens);
            let (danger, halo) = hud_colors(&look);
            let pair_ratio = linear_contrast_ratio(danger, halo);
            assert!(
                pair_ratio >= MIN_CONTRAST,
                "{preset}: danger vs halo contrast {pair_ratio:.2} < {MIN_CONTRAST}"
            );
            for (bg_name, bg) in backgrounds {
                let best = linear_contrast_ratio(danger, bg).max(linear_contrast_ratio(halo, bg));
                assert!(
                    best >= MIN_CONTRAST,
                    "{preset} on {bg_name}: best stroke contrast {best:.2} < {MIN_CONTRAST}"
                );
            }
        }
    }

    #[test]
    fn tight_two_pixel_margin_preserves_both_contrasting_strokes() {
        let band = BandSpec::new(1.0).allocate(2.0);
        assert_eq!(band.halo, 1.0);
        assert_eq!(band.outline, 1.0);
        assert_eq!(band.extra, 0.0);
    }

    #[test]
    fn offscreen_and_empty_regions_return_none() {
        assert!(compute_hud_frame([0, 0, 0, 100], (800.0, 600.0), 1.0).is_none());
        assert!(compute_hud_frame([0, 0, 100, -5], (800.0, 600.0), 1.0).is_none());
        assert!(compute_hud_frame([900, 0, 100, 100], (800.0, 600.0), 1.0).is_none());
        assert!(compute_hud_frame([-200, 0, 100, 100], (800.0, 600.0), 1.0).is_none());
    }
}
