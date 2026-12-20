// SPDX-License-Identifier: MIT

//! CPU-only Xrgb8888 fallback for compositors without Rune surfaces.

use std::ops::Range;

use super::{RgbaImageBuffer, SemanticTokens};

pub(super) struct AuthCard {
    pub dot_count: usize,
    pub verifying: bool,
    pub has_error: bool,
    pub shake_x: f32,
}

pub(super) fn render_shm_fallback_xrgb8888(
    (width, height): (u32, u32),
    wallpaper: Option<&RgbaImageBuffer>,
    tokens: &SemanticTokens,
    card: Option<AuthCard>,
) -> Vec<u8> {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut canvas = Canvas {
        w,
        h,
        buf: vec![0u8; w * h * 4],
    };
    if let Some(wp) = wallpaper.filter(|wp| wp.has_valid_pixels()) {
        let scrim = Scrim::new(tokens.is_light);
        if wp.width == width && wp.height == height {
            canvas.wallpaper(wp, &scrim);
        } else {
            canvas.scaled_wallpaper(wp, &scrim);
        }
    } else {
        canvas.gradient(tokens);
    }
    if let Some(card) = card {
        canvas.auth_card(tokens, card);
    }
    canvas.buf
}

struct Scrim {
    alpha: u32,
    rgb: [u32; 3],
}

impl Scrim {
    fn new(light: bool) -> Self {
        if light {
            Self {
                alpha: 72,
                rgb: [248, 250, 252],
            }
        } else {
            Self {
                alpha: 112,
                rgb: [8, 12, 16],
            }
        }
    }

    fn composite(&self, [r, g, b]: [u32; 3]) -> [u8; 4] {
        let inv = 255 - self.alpha;
        let blend = |src: u32, tint: u32| ((src * inv + tint * self.alpha) / 255) as u8;
        [
            blend(b, self.rgb[2]),
            blend(g, self.rgb[1]),
            blend(r, self.rgb[0]),
            0xFF,
        ]
    }
}

struct Canvas {
    w: usize,
    h: usize,
    buf: Vec<u8>,
}

impl Canvas {
    fn wallpaper(&mut self, wp: &RgbaImageBuffer, scrim: &Scrim) {
        for (dst, src) in self
            .buf
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(wp.rgba.as_chunks::<4>().0)
        {
            *dst = scrim.composite([u32::from(src[0]), u32::from(src[1]), u32::from(src[2])]);
        }
    }

    fn scaled_wallpaper(&mut self, wp: &RgbaImageBuffer, scrim: &Scrim) {
        let (w, h) = (self.w, self.h);
        let sw = wp.width as usize;
        let sh = wp.height as usize;
        let x_max = (sw - 1) as f32;
        let y_max = (sh - 1) as f32;
        let dst_w_denom = (w.saturating_sub(1)).max(1) as f32;
        let dst_h_denom = (h.saturating_sub(1)).max(1) as f32;
        for y in 0..h {
            let fy = (y as f32 / dst_h_denom) * y_max;
            let y0 = (fy.floor() as usize).min(sh - 1);
            let y1 = (y0 + 1).min(sh - 1);
            let wy = fy - y0 as f32;
            let row_dst = y * w * 4;
            for x in 0..w {
                let fx = (x as f32 / dst_w_denom) * x_max;
                let x0 = (fx.floor() as usize).min(sw - 1);
                let x1 = (x0 + 1).min(sw - 1);
                let wx = fx - x0 as f32;

                let i00 = (y0 * sw + x0) * 4;
                let i10 = (y0 * sw + x1) * 4;
                let i01 = (y1 * sw + x0) * 4;
                let i11 = (y1 * sw + x1) * 4;
                let w00 = (1.0 - wx) * (1.0 - wy);
                let w10 = wx * (1.0 - wy);
                let w01 = (1.0 - wx) * wy;
                let w11 = wx * wy;
                let sample = |channel: usize| {
                    (f32::from(wp.rgba[i00 + channel]) * w00
                        + f32::from(wp.rgba[i10 + channel]) * w10
                        + f32::from(wp.rgba[i01 + channel]) * w01
                        + f32::from(wp.rgba[i11 + channel]) * w11)
                        .round() as u32
                };
                let out = row_dst + x * 4;
                let pixel = scrim.composite([sample(0), sample(1), sample(2)]);
                self.buf[out..out + 4].copy_from_slice(&pixel);
            }
        }
    }

    fn gradient(&mut self, tokens: &SemanticTokens) {
        let (w, h) = (self.w, self.h);
        let bg_r = srgb_u8(tokens.surface.base.r);
        let bg_g = srgb_u8(tokens.surface.base.g);
        let bg_b = srgb_u8(tokens.surface.base.b);
        let acc_r = srgb_u8(tokens.surface.accent.r);
        let acc_g = srgb_u8(tokens.surface.accent.g);
        let acc_b = srgb_u8(tokens.surface.accent.b);
        // Subtle vertical gradient from `surface.base` to accent-tinted `surface.base`.
        let denom = h.saturating_sub(1).max(1) as f32;
        for y in 0..h {
            let t = (y as f32 / denom) * 0.14;
            let r = (f32::from(bg_r) * (1.0 - t) + f32::from(acc_r) * t).round() as u8;
            let g = (f32::from(bg_g) * (1.0 - t) + f32::from(acc_g) * t).round() as u8;
            let b = (f32::from(bg_b) * (1.0 - t) + f32::from(acc_b) * t).round() as u8;
            let row_start = y * w * 4;
            self.buf[row_start..row_start + w * 4]
                .as_chunks_mut::<4>()
                .0
                .fill([b, g, r, 0xFF]);
        }
    }

    fn auth_card(&mut self, tokens: &SemanticTokens, card: AuthCard) {
        let (w, h) = (self.w, self.h);
        let AuthCard {
            dot_count,
            verifying,
            has_error,
            shake_x,
        } = card;
        let card_w = 420usize.min(w.saturating_sub(32)).max(1);
        let card_h = 180usize.min(h.saturating_sub(32)).max(1);
        let cx = ((w as isize - card_w as isize) / 2 + shake_x.round() as isize)
            .clamp(0, w.saturating_sub(card_w) as isize) as usize;
        let cy = (h.saturating_sub(card_h)) / 2;

        let fill = bgr(tokens.surface.overlay);
        let border = bgr(if has_error {
            tokens.border.danger
        } else {
            tokens.border.accent
        });
        self.bordered_card(cx..cx + card_w, cy..cy + card_h, (border, fill));
        let field_y = cy + card_h / 2;
        if verifying {
            let bar_w = (card_w / 3).max(20);
            let bx = cx + (card_w.saturating_sub(bar_w)) / 2;
            self.fill_rect(
                bx..bx + bar_w,
                field_y.saturating_sub(2)..field_y + 2,
                bgr(tokens.surface.accent),
            );
        } else {
            let color = bgr(tokens.text.strong);
            let step = 10usize;
            let total_w = dot_count.saturating_mul(step);
            let start_x = cx + (card_w.saturating_sub(total_w)) / 2;
            for i in 0..dot_count {
                let dx = start_x + i * step + 3;
                self.fill_rect(
                    dx.saturating_sub(3)..dx + 3,
                    field_y.saturating_sub(3)..field_y + 3,
                    color,
                );
            }
        }
    }

    fn bordered_card(
        &mut self,
        xs: Range<usize>,
        ys: Range<usize>,
        (border, fill): ([u8; 3], [u8; 3]),
    ) {
        for y in ys.start..ys.end.min(self.h) {
            let border_y = y == ys.start || y + 1 == ys.end;
            for x in xs.start..xs.end.min(self.w) {
                let border_x = x == xs.start || x + 1 == xs.end;
                let idx = (y * self.w + x) * 4;
                let color = if border_x || border_y { border } else { fill };
                self.buf[idx..idx + 3].copy_from_slice(&color);
                self.buf[idx + 3] = 0xFF;
            }
        }
    }

    fn fill_rect(&mut self, xs: Range<usize>, ys: Range<usize>, color: [u8; 3]) {
        for y in ys.start..ys.end.min(self.h) {
            for x in xs.start..xs.end.min(self.w) {
                let idx = (y * self.w + x) * 4;
                self.buf[idx..idx + 3].copy_from_slice(&color);
            }
        }
    }
}

fn bgr(color: kylver_tokens::Rgba) -> [u8; 3] {
    [srgb_u8(color.b), srgb_u8(color.g), srgb_u8(color.r)]
}

fn srgb_u8(v: f32) -> u8 {
    if v.is_finite() {
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    } else {
        0
    }
}
