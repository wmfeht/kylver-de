// SPDX-License-Identifier: MIT

use super::*;
use crate::wgpu;
pub(super) struct PixelComparison<'a> {
    pub(super) size: (u32, u32),
    pub(super) rgba: &'a [u8],
    pub(super) original: &'a [u8],
}

impl PixelComparison<'_> {
    pub(super) fn assert_clipped_exterior(&self) {
        let Self {
            size: (w, h),
            rgba,
            original,
        } = *self;
        // 1. Every pixel strictly OUTSIDE the bounding rect [64..192, 64..192] must remain 100%
        //    crisp & identical to the original high-contrast stripes (proving scissor clipping &
        //    SDF masking).
        for y in 0..h {
            for x in 0..w {
                if !(64..192).contains(&x) || !(64..192).contains(&y) {
                    assert_eq!(
                        pixel_at(rgba, w, x, y),
                        pixel_at(original, w, x, y),
                        "pixel ({x}, {y}) outside panel rect must remain 100% crisp and untouched"
                    );
                }
            }
        }

        // 2. Pixels in the cut-off rounded corner triangles (inside [64..192]^2 bounding box but
        //    outside the 16px rounded corner arc, e.g. (65, 65), (190, 65), (65, 190), (190, 190))
        //    must remain untouched crisp stripes!
        for &(cx, cy) in &[(65, 65), (190, 65), (65, 190), (190, 190)] {
            assert_eq!(
                pixel_at(rgba, w, cx, cy),
                pixel_at(original, w, cx, cy),
                "rounded-corner exterior pixel ({cx}, {cy}) must be clipped cleanly by SDF"
            );
        }
    }

    pub(super) fn assert_blurred_interior(&self) {
        let w = self.size.0;
        let rgba = self.rgba;
        // 3. Pixels strictly INSIDE the panel rect must be measurably blurred into mid-gray
        //    intermediate values (far from pure 0 or pure 255 stripes).
        let mut interior_checked = 0_usize;
        for y in 84..172 {
            for x in 84..172 {
                let px = pixel_at(rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && (85..=170).contains(&px[1])
                        && (85..=170).contains(&px[2]),
                    "expected mid-gray blurred pixel inside panel at ({x}, {y}), got {px:?}"
                );
                interior_checked += 1;
            }
        }
        assert!(interior_checked > 5000);
    }

    pub(super) fn assert_shadow_falloff(&self, base_color: [u8; 4]) {
        let w = self.size.0;
        let rgba = self.rgba;
        // Interior of the panel rect is masked cleanly (unchanged from base_color).
        assert_eq!(
            pixel_at(rgba, w, 128, 128),
            base_color,
            "drop shadow must be masked cleanly outside the panel interior"
        );

        // Far outside the shadow scissor box remains completely untouched.
        assert_eq!(
            pixel_at(rgba, w, 4, 4),
            base_color,
            "far background outside shadow scissor must remain untouched"
        );

        // Just outside the bottom perimeter (offset +4px downward) must be smoothly darkened,
        // monotonically brightening as distance from the panel edge increases.
        let near = pixel_at(rgba, w, 128, 194)[0];
        let mid = pixel_at(rgba, w, 128, 202)[0];
        let far = pixel_at(rgba, w, 128, 214)[0];
        assert!(
            near < base_color[0] - 40,
            "near outer perimeter must be noticeably darkened (base={}, near={near})",
            base_color[0]
        );
        assert!(
            near < mid && mid < far && far <= base_color[0],
            "drop shadow must fall off smoothly with distance: near={near}, mid={mid}, far={far}"
        );
    }

    pub(super) fn assert_clear_glass(&self) {
        let Self {
            size: (w, _),
            rgba,
            original,
        } = *self;
        // Interior must be neutral mid-gray (blurred stripes with ZERO red tint!).
        for y in 90..166 {
            for x in 90..166 {
                let px = pixel_at(rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && px[0].abs_diff(px[1]) <= 2
                        && px[1].abs_diff(px[2]) <= 2,
                    "clear frosted glass at ({x}, {y}) must be neutral blurred gray with zero tint, got {px:?}"
                );
            }
        }
        // Far exterior remains crisp untouched stripes.
        assert_eq!(pixel_at(rgba, w, 4, 4), pixel_at(original, w, 4, 4));
        // Outer perimeter on a white stripe right below the glass must be darkened by the shadow.
        let white_x = 128_u32; // 128 / 4 = 32 (even => white 255)
        assert_eq!(pixel_at(original, w, white_x, 194)[0], 255);
        let shadowed_px = pixel_at(rgba, w, white_x, 194);
        assert!(
            shadowed_px[0] < 210,
            "clear frosted glass drop shadow must darken outer perimeter, got {shadowed_px:?}"
        );
    }
}

impl PixelComparison<'_> {
    pub(super) fn assert_odd_blur(&self) {
        let Self {
            size: (w, _),
            rgba,
            original,
        } = *self;
        // Outside the rect must remain crisp and untouched.
        assert_eq!(pixel_at(rgba, w, 10, 10), pixel_at(original, w, 10, 10));
        assert_eq!(pixel_at(rgba, w, 250, 185), pixel_at(original, w, 250, 185));

        // Interior of blurred rect must be smoothly blurred mid-gray.
        for y in 65..125 {
            for x in 75..180 {
                let px = pixel_at(rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && (85..=170).contains(&px[1])
                        && (85..=170).contains(&px[2]),
                    "expected mid-gray blurred pixel at odd-dim ({x}, {y}), got {px:?}"
                );
            }
        }
    }
}

impl PixelComparison<'_> {
    pub(super) fn assert_tinted_panels(&self) {
        let w = self.size.0; // Left panel interior must be blue-tinted (B significantly greater than R).
        let left_px = pixel_at(self.rgba, w, 64, 72);
        assert!(
            left_px[2] > left_px[0].saturating_add(60),
            "left panel must preserve blue tint in shared encoder, got {left_px:?}"
        );

        // Right panel interior must be red-tinted (R significantly greater than B).
        let right_px = pixel_at(self.rgba, w, 192, 72);
        assert!(
            right_px[0] > right_px[2].saturating_add(60),
            "right panel must preserve red tint in shared encoder, got {right_px:?}"
        );
    }
}

impl PixelComparison<'_> {
    pub(super) fn assert_growth_colors(&self) {
        let w = self.size.0; // Region 0 (first buffer) must still be strongly blue (not clobbered by growth or later passes!).
        let first_px = pixel_at(self.rgba, w, 32, 32);
        assert!(
            first_px[2] > 200 && first_px[0] < 40,
            "first region in initial uniform buffer must remain blue, got {first_px:?}"
        );
        // Region 139 (grown buffer) must be strongly red.
        let last_px = pixel_at(self.rgba, w, 152, 32);
        assert!(
            last_px[0] > 200 && last_px[2] < 40,
            "last region in grown uniform buffer must be red, got {last_px:?}"
        );
    }
}

impl PixelComparison<'_> {
    pub(super) fn assert_rotated_panel(&self) {
        let w = self.size.0; // Inside the physical transformed region [12..60, 48..108], high-contrast 0/255 stripes
        // must be blurred to intermediate gray values.
        let inside = pixel_at(self.rgba, w, 36, 78);
        assert!(
            inside[0] > 40 && inside[0] < 215,
            "pixel inside CCW Rotate90@1.5x panel must be blurred gray, got {inside:?}"
        );

        // Outside the physical transformed region (including logical (8, 8) unrotated area [12, 12]
        // and the opposite clockwise-rotated area [156, 42]), pixels must remain bit-exact stripes.
        for &(ox, oy) in &[(12_u32, 12_u32), (156, 42), (100, 78), (36, 20)] {
            let outside = pixel_at(self.rgba, w, ox, oy);
            let orig = pixel_at(self.original, w, ox, oy);
            assert_eq!(
                outside, orig,
                "pixel ({ox}, {oy}) outside transformed CCW Rotate90@1.5x region must stay untouched"
            );
        }
    }
}
impl Scene<'_> {
    pub(super) fn assert_device_lost(
        &self,
        pipeline: &mut BackdropBlurPipeline,
        region: &BackdropBlurRegion,
    ) {
        let ctx = self.ctx; // DeviceLost check
        ctx.mark_lost();
        let mut lost_enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-blur-lost"),
            });
        assert!(matches!(
            pipeline.encode_region_backdrop(
                ctx,
                &mut lost_enc,
                self.source,
                self.target,
                wgpu::TextureFormat::Rgba8Unorm,
                self.size,
                region,
            ),
            Err(GpuError::DeviceLost)
        ));
    }
}
