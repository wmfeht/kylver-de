// SPDX-License-Identifier: MIT

use image::{RgbaImage, imageops::overlay};
use kylver_gpu::ShmPixelFormat;
use smithay::{
    reexports::wayland_server::{
        Resource,
        protocol::{wl_output::Transform, wl_surface::WlSurface},
    },
    utils::{Logical, Point},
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
    let (buffer, viewport) = with_states(surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        let attrs = attrs.current();
        let BufferAssignment::NewBuffer(buffer) = attrs.buffer.as_ref()? else {
            return None;
        };
        if !buffer.is_alive()
            || attrs.buffer_transform != Transform::Normal
            || attrs.buffer_scale != 1
        {
            return None;
        }
        let viewport = *states.cached_state.get::<ViewportCachedState>().current();
        Some((buffer.clone(), viewport))
    })?;
    with_wl_shm_buffer_bytes(&buffer, |layout, bytes| {
        if viewport.src.is_some_and(|src| {
            src.loc.x != 0.
                || src.loc.y != 0.
                || src.size.w != f64::from(layout.width)
                || src.size.h != f64::from(layout.height)
        }) || viewport
            .dst
            .is_some_and(|size| size.w != layout.width as i32 || size.h != layout.height as i32)
        {
            return None;
        }
        *remaining = remaining.checked_sub(layout.width.checked_mul(layout.height)?)?;
        rgba(layout, bytes)
    })
    .ok()?
}

fn rgba(layout: ValidatedShmCopy, bytes: &[u8]) -> Option<RgbaImage> {
    let ValidatedShmCopy {
        width,
        height,
        stride,
        format,
        ..
    } = layout;
    if width > 2048 || height > 2048 {
        return None;
    }
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    let row_bytes = width as usize * 4;
    for row in bytes.chunks_exact(stride as usize) {
        pixels.extend_from_slice(&row[..row_bytes]);
    }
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
    RgbaImage::from_raw(width, height, pixels)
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
            let pixels = rgba(ValidatedShmCopy { format, ..layout }, &bytes).expect("valid frame");
            assert_eq!(pixels.into_raw(), expected);
        }
        assert!(
            rgba(
                ValidatedShmCopy {
                    width: 2049,
                    ..layout
                },
                &bytes
            )
            .is_none()
        );
        assert!(
            rgba(
                ValidatedShmCopy {
                    height: 2049,
                    ..layout
                },
                &bytes
            )
            .is_none()
        );
    }
}
