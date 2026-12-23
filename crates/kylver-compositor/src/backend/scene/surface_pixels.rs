// SPDX-License-Identifier: MIT

use image::{DynamicImage, RgbaImage, imageops::overlay, metadata::Orientation};
use kylver_gpu::ShmPixelFormat;
use smithay::{
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Buffer, Logical, Point, Rectangle, Size, Transform},
    wayland::{
        compositor::{BufferAssignment, SurfaceAttributes, with_states},
        viewporter::ViewportCachedState,
    },
};

use super::surface_extract::{ValidatedShmCopy, with_wl_shm_buffer_bytes};

pub(crate) fn headless_surface_pixels(surface: &WlSurface) -> Option<RgbaImage> {
    const MAX_TREE_PIXELS: u32 = 8 * 1024 * 1024;
    let mut remaining = MAX_TREE_PIXELS;
    let layers = super::headless_surface_tree(surface)?;
    compose(surface, &layers, |layer| {
        surface_layer(layer, &mut remaining)
    })
}

fn compose<T: PartialEq>(
    root: &T,
    layers: &[(T, Point<i32, Logical>)],
    mut read: impl FnMut(&T) -> Option<RgbaImage>,
) -> Option<RgbaImage> {
    let index = layers.iter().position(|(layer, _)| layer == root)?;
    let mut window = read(root)?;
    let mut paint = |canvas: &mut RgbaImage, layers: &[(T, Point<i32, Logical>)]| {
        for (layer, loc) in layers {
            let pixels = read(layer)?;
            overlay(canvas, &pixels, i64::from(loc.x), i64::from(loc.y));
        }
        Some(())
    };
    if index != 0 {
        let mut canvas = RgbaImage::new(window.width(), window.height());
        paint(&mut canvas, &layers[..index])?;
        overlay(&mut canvas, &window, 0, 0);
        window = canvas;
    }
    paint(&mut window, &layers[index + 1..])?;
    Some(window)
}

fn surface_layer(surface: &WlSurface, remaining: &mut u32) -> Option<RgbaImage> {
    // The headless backend leaves the committed buffer in SurfaceAttributes until replacement.
    let (buffer, scale, transform, viewport) = with_states(surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        let attrs = attrs.current();
        let BufferAssignment::NewBuffer(buffer) = attrs.buffer.as_ref()? else {
            return None;
        };
        let viewport = *states.cached_state.get::<ViewportCachedState>().current();
        buffer.is_alive().then(|| {
            (
                buffer.clone(),
                attrs.buffer_scale,
                Transform::from(attrs.buffer_transform),
                viewport,
            )
        })
    })?;
    let (pixels, format) = with_wl_shm_buffer_bytes(&buffer, |layout, bytes| {
        if !fits_surface(layout, scale, transform, viewport) {
            return None;
        }
        *remaining = remaining.checked_sub(layout.width.checked_mul(layout.height)?)?;
        Some((copy_buffer(layout, bytes)?, layout.format))
    })
    .ok()??;
    Some(logical_pixels(pixels, format, scale as u32, transform))
}

fn fits_surface(
    layout: ValidatedShmCopy,
    scale: i32,
    transform: Transform,
    viewport: ViewportCachedState,
) -> bool {
    if scale <= 0 || layout.width > 2048 || layout.height > 2048 {
        return false;
    }
    let size = Size::<i32, Buffer>::from((layout.width as i32, layout.height as i32));
    if size.w % scale != 0 || size.h % scale != 0 {
        return false;
    }
    let logical = size.to_logical(scale, transform);
    viewport
        .src
        .is_none_or(|src| src == Rectangle::from_size(logical.to_f64()))
        && viewport.dst.is_none_or(|dst| dst == logical)
}

fn copy_buffer(layout: ValidatedShmCopy, bytes: &[u8]) -> Option<RgbaImage> {
    let mut pixels = Vec::with_capacity((layout.width * layout.height * 4) as usize);
    let row_bytes = layout.width as usize * 4;
    for row in bytes.chunks_exact(layout.stride as usize) {
        pixels.extend_from_slice(&row[..row_bytes]);
    }
    RgbaImage::from_raw(layout.width, layout.height, pixels)
}

fn orientation(transform: Transform) -> Orientation {
    // Undo the client's counter-clockwise rotation before undoing its horizontal flip.
    match transform {
        Transform::Normal => Orientation::NoTransforms,
        Transform::_90 => Orientation::Rotate90,
        Transform::_180 => Orientation::Rotate180,
        Transform::_270 => Orientation::Rotate270,
        Transform::Flipped => Orientation::FlipHorizontal,
        Transform::Flipped90 => Orientation::Rotate90FlipH,
        Transform::Flipped180 => Orientation::FlipVertical,
        Transform::Flipped270 => Orientation::Rotate270FlipH,
    }
}

fn logical_pixels(
    buffer: RgbaImage,
    format: ShmPixelFormat,
    scale: u32,
    transform: Transform,
) -> RgbaImage {
    let mut image = DynamicImage::ImageRgba8(buffer);
    if scale > 1 {
        // Average each integer block while the channels are still premultiplied.
        image = image.thumbnail_exact(image.width() / scale, image.height() / scale);
    }
    image.apply_orientation(orientation(transform));
    let mut pixels = image.into_rgba8();
    let bgra = matches!(format, ShmPixelFormat::Argb8888 | ShmPixelFormat::Xrgb8888);
    let opaque = matches!(format, ShmPixelFormat::Xrgb8888 | ShmPixelFormat::Xbgr8888);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if bgra {
            pixel.swap(0, 2);
        }
        if opaque {
            pixel[3] = 255;
        } else if pixel[3] < 255 {
            let alpha = u32::from(pixel[3]);
            for value in &mut pixel[..3] {
                let straight = (u32::from(*value) * 255 + alpha / 2)
                    .checked_div(alpha)
                    .unwrap_or(0);
                *value = straight.min(255) as u8;
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_capture_clips_layers_in_painter_order() {
        let layers = [(1, (-1, 0).into()), (2, (0, 0).into()), (3, (1, 0).into())];
        let canvas = compose(&2, &layers, |id| {
            let color = match id {
                1 => [255, 0, 0, 255],
                2 => [0, 0, 255, 128],
                _ => [0, 255, 0, 255],
            };
            Some(RgbaImage::from_pixel(2, 1, image::Rgba(color)))
        })
        .expect("composited image");
        assert_eq!(canvas.dimensions(), (2, 1));
        let mixed = canvas.get_pixel(0, 0).0;
        // Floating-point source-over rounds down by up to one code value.
        for (actual, expected) in mixed.into_iter().zip([127, 0, 128, 255]) {
            assert!(actual.abs_diff(expected) <= 1);
        }
        assert_eq!(canvas.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert!(compose(&2, &layers, |id| (*id != 3).then(|| RgbaImage::new(2, 1))).is_none());
    }

    #[test]
    fn headless_capture_ignores_padding_and_normalizes_channels() {
        let layout = ValidatedShmCopy {
            width: 1,
            height: 2,
            stride: 8,
            offset: 0,
            byte_len: 16,
            format: ShmPixelFormat::Argb8888,
        };
        let bytes = [0, 32, 64, 128, 9, 9, 9, 9, 1, 2, 3, 0, 8, 8, 8, 8];
        for (format, expected) in [
            (ShmPixelFormat::Argb8888, [128, 64, 0, 128, 0, 0, 0, 0]),
            (ShmPixelFormat::Abgr8888, [0, 64, 128, 128, 0, 0, 0, 0]),
            (ShmPixelFormat::Xbgr8888, [0, 32, 64, 255, 1, 2, 3, 255]),
            (ShmPixelFormat::Xrgb8888, [64, 32, 0, 255, 3, 2, 1, 255]),
        ] {
            let buffer = copy_buffer(layout, &bytes).expect("valid frame");
            let pixels = logical_pixels(buffer, format, 1, Transform::Normal);
            assert_eq!(pixels.into_raw(), expected);
        }
    }

    #[test]
    fn headless_capture_restores_all_wayland_orientations() {
        let buffer =
            RgbaImage::from_fn(3, 2, |x, y| image::Rgba([(1 + 3 * y + x) as u8, 0, 0, 255]));
        for (transform, size, expected) in [
            (Transform::Normal, (3, 2), [1, 2, 3, 4, 5, 6]),
            (Transform::_90, (2, 3), [4, 1, 5, 2, 6, 3]),
            (Transform::_180, (3, 2), [6, 5, 4, 3, 2, 1]),
            (Transform::_270, (2, 3), [3, 6, 2, 5, 1, 4]),
            (Transform::Flipped, (3, 2), [3, 2, 1, 6, 5, 4]),
            (Transform::Flipped90, (2, 3), [1, 4, 2, 5, 3, 6]),
            (Transform::Flipped180, (3, 2), [4, 5, 6, 1, 2, 3]),
            (Transform::Flipped270, (2, 3), [6, 3, 5, 2, 4, 1]),
        ] {
            let pixels = logical_pixels(buffer.clone(), ShmPixelFormat::Abgr8888, 1, transform);
            assert_eq!(pixels.dimensions(), size, "{transform:?}");
            assert_eq!(
                pixels.pixels().map(|p| p[0]).collect::<Vec<_>>(),
                expected,
                "{transform:?}"
            );
        }
    }

    #[test]
    fn headless_capture_averages_scaled_blocks_before_removing_alpha() {
        let buffer = RgbaImage::from_fn(4, 2, |x, y| {
            image::Rgba(match (x, y) {
                (0, 0) => [0, 0, 255, 255],
                (0..=1, _) => [0; 4],
                (3, 1) => [255, 0, 0, 255],
                _ => [0, 255, 0, 255],
            })
        });
        let pixels = logical_pixels(buffer, ShmPixelFormat::Argb8888, 2, Transform::_90);
        assert_eq!(pixels.dimensions(), (1, 2));
        assert_eq!(pixels.into_raw(), [255, 0, 0, 64, 0, 191, 64, 255]);
    }

    #[test]
    fn headless_capture_requires_integral_unstretched_logical_layers() {
        let layout = ValidatedShmCopy {
            width: 12,
            height: 6,
            stride: 48,
            offset: 0,
            byte_len: 288,
            format: ShmPixelFormat::Xbgr8888,
        };
        let fits =
            |layout, scale, viewport| fits_surface(layout, scale, Transform::Flipped90, viewport);
        let size = Size::from((2, 4));
        let full = ViewportCachedState {
            src: Some(Rectangle::from_size(size.to_f64())),
            dst: Some(size),
        };
        assert!(fits(layout, 3, full));
        assert!(fits(layout, 3, ViewportCachedState::default()));
        for scale in [-1, 0, 4, 13] {
            assert!(!fits(layout, scale, ViewportCachedState::default()));
        }
        for (width, height) in [(11, 6), (12, 5), (2049, 6), (12, 2049)] {
            assert!(!fits(
                ValidatedShmCopy {
                    width,
                    height,
                    ..layout
                },
                3,
                ViewportCachedState::default()
            ));
        }
        assert!(!fits(
            layout,
            3,
            ViewportCachedState {
                dst: Some((4, 2).into()),
                ..full
            }
        ));
        assert!(!fits(
            layout,
            3,
            ViewportCachedState {
                src: Some(Rectangle::new((0.5, 0.).into(), (1.5, 4.).into())),
                ..full
            }
        ));
    }
}
