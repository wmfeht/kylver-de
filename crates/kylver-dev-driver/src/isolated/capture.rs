// SPDX-License-Identifier: MIT

use std::io::BufRead;
use std::time::{Duration, Instant};

use image::RgbaImage;
use kylver_protocol::automation::{
    Environment, OutcomeStrength, Request, command::Command, read_frame,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Code, Isolated, Op,
    images::{ApplicationControl, Failure, check_window_annotation},
    input,
};

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Header {
    Captured { frame_id: u64, size: [u32; 2] },
    Blocked {},
}

type Frame = (u64, RgbaImage);

fn receive(reader: &mut dyn BufRead) -> Option<Result<Frame, Code>> {
    let Header::Captured {
        frame_id,
        size: [w, h],
    } = read_frame(reader, 128).ok()??
    else {
        return Some(Err(Code::Blocked));
    };
    if !(1..=2048).contains(&w) || !(1..=2048).contains(&h) {
        return None;
    }
    let mut pixels = RgbaImage::new(w, h);
    reader.read_exact(&mut pixels).ok()?;
    Some(Ok((frame_id, pixels)))
}

struct Overlay {
    frame_id: u64,
    controls: Vec<ApplicationControl>,
}

impl Overlay {
    fn for_frame(self, frame_id: u64) -> Result<Vec<ApplicationControl>, Code> {
        if self.frame_id != frame_id {
            return Err(Code::StaleFrame);
        }
        Ok(self.controls)
    }
}

impl Isolated {
    pub(crate) fn image(&mut self, op: Op, args: Value) -> Result<Value, Failure> {
        self.require("inspect")?;
        self.require("capture")?;
        let window = self.app.as_ref().ok_or(Code::Denied)?.window_id();
        let request = Request {
            id: 0.into(),
            op,
            args: args.as_object().ok_or(Code::InvalidArgument)?.clone(),
        };
        let typed = request.decode(Environment::Isolated, OutcomeStrength::Committed)?;
        let options = match typed.command {
            Command::ImageRead(_) => return self.images.read(args).map_err(Into::into),
            Command::UiScreenshot(opts) => opts,
            _ => return Err(Code::Unsupported.into()),
        };
        let surface = options
            .window
            .as_ref()
            .or(options.surface.as_ref())
            .ok_or(Code::InvalidArgument)?
            .clone();
        if self.refs.resolve_window(&self.id, &surface)? != window {
            return Err(Code::Denied.into());
        }
        let scene = self.snapshot()?;
        input::guard(&scene, window, None)?;
        let revision = scene.structural_revision;
        let overlay = if let Some(annotate) = &options.annotate {
            check_window_annotation(annotate)?;
            let frame_id = self.sample_frame(window, Instant::now() + Duration::from_secs(2))?;
            let controls = self.window_controls(&scene, window)?;
            Some(Overlay { frame_id, controls })
        } else {
            None
        };
        let query = json!({"capture":window,"revision":revision});
        let (frame_id, pixels) =
            input::exchange(&mut self.child, &query, receive)?.ok_or(Code::Unavailable)??;
        let controls = overlay
            .map(|map| map.for_frame(frame_id))
            .transpose()?
            .unwrap_or_default();
        self.images
            .window_image(surface, revision, frame_id, pixels, options, controls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::automation::write_frame;

    #[test]
    fn isolated_atspi_rejects_frame_replacement_during_discovery() {
        let overlay = || Overlay {
            frame_id: 21,
            controls: vec![ApplicationControl {
                role: "button".into(),
                name: "Save".into(),
                bounds_px: [2, 5, 72, 24],
            }],
        };
        assert!(matches!(overlay().for_frame(22), Err(Code::StaleFrame)));
        assert_eq!(overlay().for_frame(21).expect("same frame")[0].name, "Save");
    }

    #[test]
    fn isolated_capture_pipe_accepts_only_complete_bounded_frames() {
        fn frame(size: [u32; 2]) -> Vec<u8> {
            let mut bytes = Vec::new();
            write_frame(
                &mut bytes,
                &json!({"status":"captured","frame_id":42,"size":size}),
                128,
            )
            .expect("header");
            bytes.extend_from_slice(&[1, 2, 3, 255]);
            bytes
        }
        for bad in [[0, 0], [1, 2], [2049, 1], [1, 2049], [u32::MAX, u32::MAX]] {
            assert!(receive(&mut frame(bad).as_slice()).is_none());
        }
        let (id, pixels) = receive(&mut frame([1, 1]).as_slice())
            .expect("complete")
            .expect("accepted");
        assert_eq!(id, 42);
        assert_eq!(pixels.into_raw(), [1, 2, 3, 255]);
        assert_eq!(
            receive(&mut &b"{\"status\":\"blocked\"}\n"[..]),
            Some(Err(Code::Blocked))
        );
    }
}
