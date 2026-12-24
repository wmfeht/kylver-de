// SPDX-License-Identifier: MIT

use image::{RgbaImage, imageops};
use kylver_protocol::automation::geometry::Transform;

pub(crate) fn is_normal(transform: &Transform) -> bool {
    *transform == Transform::Normal
}

pub(crate) fn displayed_size([w, h]: [u32; 2], transform: Transform) -> [u32; 2] {
    match transform {
        Transform::Rotate90
        | Transform::Rotate270
        | Transform::Flipped90
        | Transform::Flipped270 => [h, w],
        Transform::Normal | Transform::Rotate180 | Transform::Flipped | Transform::Flipped180 => {
            [w, h]
        }
    }
}

pub(crate) fn apply(image: RgbaImage, transform: Transform) -> RgbaImage {
    match transform {
        Transform::Normal => image,
        Transform::Rotate90 => imageops::rotate270(&image),
        Transform::Rotate180 => imageops::rotate180(&image),
        Transform::Rotate270 => imageops::rotate90(&image),
        Transform::Flipped => imageops::flip_horizontal(&image),
        Transform::Flipped90 => imageops::flip_horizontal(&imageops::rotate90(&image)),
        Transform::Flipped180 => imageops::flip_vertical(&image),
        Transform::Flipped270 => imageops::flip_horizontal(&imageops::rotate270(&image)),
    }
}

pub(crate) fn forward_point([x, y]: [f64; 2], [w, h]: [u32; 2], transform: Transform) -> [f64; 2] {
    let (w, h) = (f64::from(w), f64::from(h));
    match transform {
        Transform::Normal => [x, y],
        Transform::Rotate90 => [y, w - x],
        Transform::Rotate180 => [w - x, h - y],
        Transform::Rotate270 => [h - y, x],
        Transform::Flipped => [w - x, y],
        Transform::Flipped90 => [y, x],
        Transform::Flipped180 => [x, h - y],
        Transform::Flipped270 => [h - y, w - x],
    }
}

pub(crate) fn forward_rect(
    [x0, y0, x1, y1]: [f64; 4],
    unrotated_size: [u32; 2],
    transform: Transform,
) -> [f64; 4] {
    let a = forward_point([x0, y0], unrotated_size, transform);
    let b = forward_point([x1, y1], unrotated_size, transform);
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[0].max(b[0]),
        a[1].max(b[1]),
    ]
}

#[cfg(test)]
mod tests {
    use image::Rgba;
    use kylver_protocol::automation::geometry::CoordinateMapper;

    use super::*;

    const ALL: [Transform; 8] = [
        Transform::Normal,
        Transform::Rotate90,
        Transform::Rotate180,
        Transform::Rotate270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];

    #[test]
    fn pixel_transform_matches_coordinate_mapper_inverse() {
        let mut src = RgbaImage::new(5, 3);
        for y in 0..3 {
            for x in 0..5 {
                src.put_pixel(x, y, Rgba([x as u8 * 40, y as u8 * 60, 128, 255]));
            }
        }
        let target = [3_u32, 1_u32];
        let color = *src.get_pixel(target[0], target[1]);
        for transform in ALL {
            let rotated = apply(src.clone(), transform);
            let disp = displayed_size([5, 3], transform);
            assert_eq!([rotated.width(), rotated.height()], disp);
            let center = forward_point(
                [f64::from(target[0]) + 0.5, f64::from(target[1]) + 0.5],
                [5, 3],
                transform,
            );
            let px = [center[0].floor() as u32, center[1].floor() as u32];
            assert_eq!(
                *rotated.get_pixel(px[0], px[1]),
                color,
                "pixel mismatch for {transform:?}"
            );
            let mapper =
                CoordinateMapper::new([0., 0.], 120, transform, disp, disp).expect("mapper");
            let back = mapper.pixel_center_logical(px).expect("inverse");
            assert!(
                (back[0] - (f64::from(target[0]) + 0.5)).abs() < 1e-9
                    && (back[1] - (f64::from(target[1]) + 0.5)).abs() < 1e-9,
                "round-trip mismatch for {transform:?}: {back:?}"
            );
        }
    }

    #[test]
    fn rect_forward_maps_fractional_scaled_bounds() {
        let rect = [15.0, 30.0, 120.0, 75.0];
        for transform in ALL {
            let mapped = forward_rect(rect, [300, 180], transform);
            assert!(mapped[0] < mapped[2] && mapped[1] < mapped[3]);
            let disp = displayed_size([300, 180], transform);
            assert!(mapped[0] >= 0.0 && mapped[1] >= 0.0);
            assert!(mapped[2] <= f64::from(disp[0]) && mapped[3] <= f64::from(disp[1]));
        }
    }
}
