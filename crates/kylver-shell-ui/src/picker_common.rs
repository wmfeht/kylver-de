// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::{Color, El, Shadow, el};

pub(crate) const LARGE_IMAGE_BYTES: u64 = 1_048_576;
pub(crate) const PREFETCH_RADIUS: usize = 4;
pub(crate) const PREFETCH_MAX_PX: u32 = 960;
pub(crate) const MAX_DOTS: usize = 15;
pub(crate) const DOT_TARGET_SIZE: f32 = 24.0;
pub(crate) const DOT_MARK_SIZE: f32 = 6.0;
pub(crate) const DOT_GAP: f32 = 2.0;
pub(crate) const RAIL_PAD_H: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardTransform {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) translate_x: f32,
    pub(crate) translate_y: f32,
    pub(crate) scale: f32,
    pub(crate) opacity: f32,
    pub(crate) z_index: i32,
    pub(crate) abs_delta: usize,
    pub(crate) is_active: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DiffuseBackdropSpec {
    pub(crate) key: &'static str,
    pub(crate) hero_w: f32,
    pub(crate) hero_h: f32,
    pub(crate) stage_w: f32,
    pub(crate) inset: f32,
    pub(crate) is_light: bool,
}

#[must_use]
pub(crate) fn resolve_radius(corner_radius: f32, max_radius: f32) -> f32 {
    if !corner_radius.is_finite() || corner_radius <= 0.0 {
        return 0.0;
    }
    corner_radius.min(max_radius)
}

#[must_use]
pub(crate) fn pill_radius(corner_radius: f32) -> f32 {
    if !corner_radius.is_finite() || corner_radius <= 0.0 {
        0.0
    } else {
        999.0
    }
}

#[must_use]
pub(crate) fn positive_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CardScrim {
    pub(crate) abs_delta: usize,
    pub(crate) is_light: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DotWindowSpec {
    pub(crate) count: usize,
    pub(crate) selected: usize,
    pub(crate) max_width: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CarouselDrag {
    pub(crate) start_idx: usize,
    pub(crate) dx: f32,
    pub(crate) hero_w: f32,
    pub(crate) count: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FontSpec {
    pub(crate) size: f32,
    pub(crate) weight: f32,
}

#[must_use]
pub(crate) fn card_scrim_opacity(spec: CardScrim) -> f32 {
    match spec.abs_delta {
        0 => 0.0,
        1 => {
            if spec.is_light {
                0.22
            } else {
                0.28
            }
        }
        2 => {
            if spec.is_light {
                0.38
            } else {
                0.48
            }
        }
        _ => {
            if spec.is_light {
                0.50
            } else {
                0.62
            }
        }
    }
}

#[must_use]
pub(crate) fn card_motion(reduce_motion: bool) -> rune::Spring {
    if reduce_motion {
        rune::Spring::NONE
    } else {
        rune::Spring::new(0.34, 0.10)
    }
}

#[must_use]
pub(crate) fn reflow_motion(reduce_motion: bool) -> rune::Spring {
    if reduce_motion {
        rune::Spring::NONE
    } else {
        rune::Spring::new(0.4, 0.0)
    }
}

#[must_use]
pub(crate) fn bg_deep(look: &KylverLook) -> Color {
    Color {
        r: (look.bg_base.r * 0.72).clamp(0.0, 1.0),
        g: (look.bg_base.g * 0.72).clamp(0.0, 1.0),
        b: (look.bg_base.b * 0.72).clamp(0.0, 1.0),
        a: look.bg_base.a,
    }
}

#[must_use]
pub(crate) fn dot_window(spec: DotWindowSpec) -> (usize, usize) {
    if spec.count == 0 {
        return (0, 0);
    }
    let avail = (spec.max_width - 2.0 * RAIL_PAD_H).max(0.0);
    let fit = ((avail + DOT_GAP) / (DOT_TARGET_SIZE + DOT_GAP))
        .floor()
        .max(1.0) as usize;
    let limit = MAX_DOTS.min(fit);
    if spec.count <= limit {
        return (0, spec.count);
    }
    let half = limit / 2;
    let clamped = spec.selected.min(spec.count.saturating_sub(1));
    let start = clamped.saturating_sub(half).min(spec.count - limit);
    (start, start + limit)
}

fn has_valid_local_prefix(path: &str) -> bool {
    if path.len() < 2 {
        return false;
    }
    if !path.starts_with('/') || path.starts_with("//") {
        return false;
    }
    !path.contains("://")
}

fn has_invalid_path_byte(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7F || byte == b'\\'
}

#[must_use]
pub(crate) fn sanitize_local_path(raw: Option<&str>) -> Option<&str> {
    // Lexical check preserves valid user symlinks inside allowed local directories.
    let path = raw?;
    if !has_valid_local_prefix(path) {
        return None;
    }
    if path.bytes().any(has_invalid_path_byte) {
        return None;
    }
    if path.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(path)
}

#[must_use]
pub(crate) fn sanitize_local_image_path(raw: Option<&str>) -> Option<&str> {
    sanitize_local_path(raw)
}

#[must_use]
pub(crate) fn render_diffuse_backdrop(spec: DiffuseBackdropSpec) -> El {
    let backdrop_w = (spec.hero_w * 0.92).floor();
    let backdrop_h = (spec.hero_h * 0.82).floor();
    let backdrop_r = (backdrop_h * 0.5).floor();
    let (s1_y, s1_blur, s1_spread, s1_a, s2_y, s2_blur, s2_spread, s2_a) = if spec.is_light {
        (10.0, 112.0, 16.0, 0x34_u8, 14.0, 52.0, 2.0, 0x20_u8)
    } else {
        (12.0, 128.0, 24.0, 0x78_u8, 16.0, 64.0, 4.0, 0x54_u8)
    };
    el().key(spec.key)
        .absolute(
            ((spec.stage_w - backdrop_w) * 0.5).floor(),
            (spec.inset + (spec.hero_h - backdrop_h) * 0.5).floor(),
        )
        .size(backdrop_w, backdrop_h)
        .radius(backdrop_r)
        .box_shadow(Shadow {
            x: 0.0,
            y: s1_y,
            blur: s1_blur,
            spread: s1_spread,
            color: Color::srgba_u8(0, 0, 0, s1_a),
            inset: false,
        })
        .box_shadow(Shadow {
            x: 0.0,
            y: s2_y,
            blur: s2_blur,
            spread: s2_spread,
            color: Color::srgba_u8(0, 0, 0, s2_a),
            inset: false,
        })
        .paint_order(1)
}

#[must_use]
pub(crate) fn apply_panel_surface_effects(node: El, look: &KylverLook) -> El {
    let Some(dec) = look.active_panel_decoration() else {
        return look.effects.apply_to(node);
    };
    let node = match dec.border.filter(|_| look.effects.panel_border) {
        Some(border) => border.apply_to(node),
        None => node,
    };
    dec.apply_effects_to(node)
}

#[must_use]
pub(crate) fn carousel_drag_target(drag: CarouselDrag) -> usize {
    if drag.count == 0 {
        return 0;
    }
    let threshold = (drag.hero_w * 0.22).floor().max(64.0);
    let ratio = drag.dx / threshold;
    let offset = if ratio >= 0.0 {
        (ratio + 0.5).floor() as isize
    } else {
        (ratio - 0.5).ceil() as isize
    };
    let max_idx = drag.count.saturating_sub(1);
    (drag.start_idx as isize - offset).clamp(0, max_idx as isize) as usize
}

#[must_use]
pub(crate) fn pop_utf8_char(s: &mut String) -> bool {
    s.pop().is_some()
}

#[must_use]
pub(crate) fn is_printable_text(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|ch| ch >= ' ' && ch != '\x7f')
}

#[must_use]
pub(crate) fn card_inactive_shadow(is_active: bool) -> Option<Shadow> {
    (!is_active).then_some(Shadow {
        x: 0.0,
        y: 12.0,
        blur: 28.0,
        spread: 0.0,
        color: Color::srgba_u8(0, 0, 0, 0x55),
        inset: false,
    })
}

#[must_use]
pub(crate) fn wheel_direction(ev: &rune::WheelEvent) -> isize {
    let delta = if ev.dx.abs() > 0.01 { ev.dx } else { ev.dy };
    if delta > 0.01 {
        1
    } else if delta < -0.01 {
        -1
    } else {
        0
    }
}

#[must_use]
pub(crate) fn body_font(look: &KylverLook, spec: FontSpec) -> rune::TextStyle {
    rune::TextStyle {
        size: spec.size * look.font_scale(),
        weight: spec.weight,
        ..look.kit.ty.ui
    }
}

#[must_use]
pub(crate) fn themed_color(raw: Option<&str>, fallback: Color) -> Color {
    raw.and_then(crate::luau_renderer::parse_hex_color)
        .unwrap_or(fallback)
}
