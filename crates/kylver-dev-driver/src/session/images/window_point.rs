// SPDX-License-Identifier: MIT

use super::{Capture, Code, CoordinateMapper, Duration, Store, Transform};

impl Store {
    pub(super) fn capture(&self, id: &str) -> Result<&Capture, Code> {
        self.current
            .as_ref()
            .filter(|c| c.id == id && c.created.elapsed() < Duration::from_secs(30))
            .ok_or(Code::StaleCapture)
    }

    pub(crate) fn window_point(
        &self,
        id: &str,
        pixel: [u32; 2],
    ) -> Result<(u64, u64, [u32; 2]), Code> {
        let capture = self.capture(id)?;
        let point = CoordinateMapper::new(
            capture.offset.map(f64::from),
            120,
            Transform::Normal,
            capture.native.dimensions().into(),
            capture.preview,
        )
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
        let mut capture = store.next_capture("win", 42, 7, RgbaImage::new(25, 13), [20, 30]);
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
