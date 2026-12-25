// SPDX-License-Identifier: MIT

use super::{Capture, Code, CoordinateMapper, Duration, Store, Transform};

impl Capture {
    pub(super) fn window_mapper(&self) -> Option<CoordinateMapper> {
        CoordinateMapper::new(
            self.offset.map(f64::from),
            120,
            Transform::Normal,
            self.native.dimensions().into(),
            self.preview,
        )
    }
}

impl Store {
    pub(super) fn capture(&self, id: &str) -> Result<&Capture, Code> {
        self.current
            .as_ref()
            .filter(|c| c.id == id && c.created.elapsed() < Duration::from_secs(30))
            .ok_or(Code::StaleCapture)
    }

    pub(crate) fn window_source(&self, id: &str) -> Result<&str, Code> {
        self.capture(id)?
            .window
            .as_deref()
            .ok_or(Code::StaleCapture)
    }

    pub(crate) fn mark_pixel(&self, id: &str, mark: u32) -> Result<[u32; 2], Code> {
        self.capture(id)?
            .window_marks
            .points
            .get(&(mark as usize))
            .copied()
            .ok_or(Code::NotFound)?
    }

    pub(crate) fn verify_controls(
        &self,
        id: &str,
        controls: &[super::ApplicationControl],
    ) -> Result<(), Code> {
        if self.capture(id)?.window_marks.controls != controls {
            return Err(Code::StaleTarget);
        }
        Ok(())
    }

    pub(crate) fn window_point(
        &self,
        id: &str,
        pixel: [u32; 2],
    ) -> Result<(u64, u64, [u32; 2]), Code> {
        let capture = self.capture(id)?;
        let point = capture
            .window_mapper()
            .and_then(|mapper| mapper.pixel_center_logical(pixel))
            .ok_or(Code::InvalidArgument)?;
        Ok((
            capture.revision,
            capture.frame_id,
            point.map(|x| x.floor() as u32),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    #[test]
    fn isolated_click_uses_current_preview_centers_and_window_crop() {
        let mut store = Store::default();
        let source = super::super::CaptureSource {
            native: RgbaImage::new(25, 13),
            offset: [20, 30],
            unrotated_size: [25, 13],
            transform: Transform::Normal,
        };
        let mut capture = store.next_capture("win", 42, 7, source);
        capture.preview_image(Some(10));
        let id = capture.id.clone();
        store.current = Some(capture);
        assert_eq!(store.window_point(&id, [0, 0]), Ok((42, 7, [21, 31])));
        assert_eq!(store.window_point(&id, [9, 4]), Ok((42, 7, [43, 41])));
        for point in [[10, 0], [0, 5], [u32::MAX, u32::MAX]] {
            assert_eq!(store.window_point(&id, point), Err(Code::InvalidArgument));
        }
        assert_eq!(
            store.window_point("foreign", [0, 0]),
            Err(Code::StaleCapture)
        );
        store.current.as_mut().expect("current").created -= Duration::from_secs(31);
        assert_eq!(store.window_point(&id, [0, 0]), Err(Code::StaleCapture));
    }
}
