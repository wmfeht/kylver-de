// SPDX-License-Identifier: MIT

use image::{DynamicImage, RgbaImage, metadata::Orientation};
use smithay::{
    utils::{Buffer, Logical, Rectangle, Size, Transform},
    wayland::viewporter::ViewportCachedState,
};

pub(in crate::backend) struct HeadlessViewport {
    pub(in crate::backend) destination: Size<i32, Logical>,
    source: Option<Rectangle<f64, Logical>>,
    scale: u32,
    transform: Transform,
    pixel_cost: u32,
}

impl HeadlessViewport {
    pub(in crate::backend) fn new(
        buffer: Size<i32, Buffer>,
        scale: i32,
        transform: Transform,
        viewport: ViewportCachedState,
    ) -> Option<Self> {
        let input = pixel_count(buffer)?;
        if scale <= 0 || buffer.w % scale != 0 || buffer.h % scale != 0 {
            return None;
        }
        let logical = buffer.to_logical(scale, transform);
        let full = Rectangle::from_size(logical.to_f64());
        let source = viewport.src.unwrap_or(full);
        if source.size.w <= 0. || source.size.h <= 0. || !full.contains_rect(source) {
            return None;
        }
        let destination = viewport.size().unwrap_or(logical);
        if viewport.dst.is_none() && source.size != destination.to_f64() {
            return None;
        }
        Some(Self {
            destination,
            source: (source != full || destination != logical).then_some(source),
            scale: scale as u32,
            transform,
            pixel_cost: input.max(pixel_count(destination)?),
        })
    }

    pub(super) fn charge(&self, remaining: &mut u32) -> Option<()> {
        *remaining = remaining.checked_sub(self.pixel_cost)?;
        Some(())
    }

    pub(super) fn map(self, buffer: RgbaImage) -> RgbaImage {
        let mut image = DynamicImage::ImageRgba8(buffer);
        if self.source.is_none() && self.scale > 1 {
            // Average each integer block while the channels are still premultiplied.
            image = image.thumbnail_exact(image.width() / self.scale, image.height() / self.scale);
        }
        image.apply_orientation(orientation(self.transform));
        let oriented = image.into_rgba8();
        match self.source {
            Some(source) => self.sample(&oriented, source),
            None => oriented,
        }
    }

    fn sample(&self, oriented: &RgbaImage, source: Rectangle<f64, Logical>) -> RgbaImage {
        let width = self.destination.w as u32;
        let height = self.destination.h as u32;
        // Sample pixel centers at buffer precision so a fractional crop never blends in adjacent pixels.
        let scale = f64::from(self.scale);
        let sample = |i: u32, start: f64, extent: f64, count: u32| {
            ((start + (f64::from(i) + 0.5) * extent / f64::from(count)) * scale) as u32
        };
        RgbaImage::from_fn(width, height, |x, y| {
            let x = sample(x, source.loc.x, source.size.w, width);
            let y = sample(y, source.loc.y, source.size.h, height);
            *oriented.get_pixel(x, y)
        })
    }
}

fn pixel_count<K>(size: Size<i32, K>) -> Option<u32> {
    let valid = 1..=2048;
    (valid.contains(&size.w) && valid.contains(&size.h)).then(|| (size.w * size.h) as u32)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_capture_requires_bounded_integral_buffer_geometry() {
        let fits = |buffer, scale| {
            HeadlessViewport::new(
                buffer,
                scale,
                Transform::Flipped90,
                ViewportCachedState::default(),
            )
            .is_some()
        };
        assert!(fits((12, 6).into(), 3));
        for scale in [-1, 0, 4, 13] {
            assert!(!fits((12, 6).into(), scale));
        }
        for size in [(0, 6), (11, 6), (12, 5), (2049, 6), (12, 2049)] {
            assert!(!fits(size.into(), 3));
        }
    }

    #[test]
    fn headless_capture_validates_crop_after_rotation_and_scale() {
        let view = |x, y, w, h, dst| {
            let src = Some(Rectangle::new((x, y).into(), (w, h).into()));
            HeadlessViewport::new(
                (12, 6).into(),
                3,
                Transform::Flipped90,
                ViewportCachedState { src, dst },
            )
        };
        let dst = Some((4, 2).into());
        assert!(view(0., 0., 2., 4., dst).is_some());
        assert!(view(0., 0., 4., 2., dst).is_none());
        assert!(view(-0.5, 0., 1., 1., dst).is_none());
        assert!(view(0., 1., 1., 3.25, dst).is_none());
        assert!(view(0., 0., 0., 1., dst).is_none());
        assert!(view(f64::NAN, 0., 1., 1., dst).is_none());
        assert!(view(0.5, 0., 1.5, 4., dst).is_some());
        assert!(view(0.5, 0., 1.5, 4., None).is_none());
        let crop = view(0.5, 0., 1., 4., None).expect("integral size");
        assert_eq!(crop.destination, (1, 4).into());
    }

    #[test]
    fn headless_capture_limits_stretched_layers_and_charges_the_larger_area() {
        let view = |size, destination| {
            let viewport = ViewportCachedState {
                src: None,
                dst: Some(destination),
            };
            HeadlessViewport::new(size, 1, Transform::Normal, viewport)
        };
        let small = (1, 1).into();
        for dst in [(0, 1), (1, 0), (2049, 1), (1, 2049), (i32::MAX, i32::MAX)] {
            assert!(view(small, dst.into()).is_none());
        }
        let stretched = view(small, (2048, 2048).into()).expect("bounded stretch");
        let shrunk = view((2048, 2048).into(), (1, 1).into()).expect("bounded shrink");
        let mut remaining = 8 * 1024 * 1024;
        stretched.charge(&mut remaining).expect("first layer");
        shrunk.charge(&mut remaining).expect("second layer");
        assert_eq!(remaining, 0);
        assert!(stretched.charge(&mut remaining).is_none());
    }

    #[test]
    fn headless_capture_samples_fractional_crop_without_crossing_its_edges() {
        let src = Rectangle::new((0.5, 0.5).into(), (1., 0.5).into());
        let viewport = ViewportCachedState {
            src: Some(src),
            dst: Some((4, 3).into()),
        };
        let view = HeadlessViewport::new((4, 4).into(), 2, Transform::_90, viewport).expect("crop");
        let buffer = RgbaImage::from_fn(4, 4, |x, y| image::Rgba([(4 * y + x) as u8, 0, 0, 255]));
        let pixels = view.map(buffer);
        assert_eq!(pixels.dimensions(), (4, 3));
        for row in pixels.rows() {
            assert_eq!(row.map(|p| p[0]).collect::<Vec<_>>(), [9, 9, 5, 5]);
        }
    }
}
