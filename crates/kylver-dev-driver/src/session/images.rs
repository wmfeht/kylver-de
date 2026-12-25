// SPDX-License-Identifier: MIT

mod annotation;
mod delivery;
pub(crate) mod transform;
mod window_point;

use std::io::Cursor;
use std::time::{Duration, Instant};

use image::{ImageFormat, RgbaImage, imageops};
use kylver_protocol::automation::{
    Delivery, Image, MAX_REPLY_BYTES, Reply, command,
    geometry::{CoordinateMapper, Transform},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Code, Op, Response, Session};
use annotation::Annotation;
pub(crate) use delivery::modes;

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct ApplicationControl {
    pub role: String,
    pub name: String,
    pub bounds_px: [i32; 4],
}

pub(crate) fn check_window_annotation(options: &command::Annotation) -> Result<(), Code> {
    if options.mode != command::Mode::Accessibility
        || options.strategy == command::Strategy::Adaptive
        || options.action.is_some()
    {
        return Err(Code::Unsupported);
    }
    Ok(())
}

pub(crate) enum Failure {
    Code(Code),
    Size { bytes: usize, limit: usize },
}

impl From<Code> for Failure {
    fn from(value: Code) -> Self {
        Self::Code(value)
    }
}

impl Failure {
    pub(super) fn reply(self, id: Value) -> Reply {
        match self {
            Self::Code(code) => super::reply(id, Err(code)),
            Self::Size { bytes, limit } => {
                let mut failure = super::reply(id, Err(Code::ImageTooLarge));
                if let Some(error) = &mut failure.error {
                    error.details.insert("bytes".into(), bytes.into());
                    error.details.insert("limit".into(), limit.into());
                }
                failure
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    #[serde(default)]
    delivery: Delivery,
    #[serde(alias = "scope")]
    surface: Option<String>,
    region_px: Option<[u32; 4]>,
    max_width_px: Option<u32>,
    capture: Option<String>,
    annotate: Option<Annotation>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Default)]
pub(crate) struct Store {
    serial: u64,
    current: Option<Capture>,
    delivery: delivery::DeliveryStore,
}

#[derive(Default)]
struct WindowMarks {
    controls: Vec<ApplicationControl>,
    points: std::collections::BTreeMap<usize, Result<[u32; 2], Code>>,
}

struct Capture {
    window: Option<String>,
    window_marks: WindowMarks,
    id: String,
    revision: u64,
    frame_id: u64,
    created: Instant,
    native: RgbaImage,
    offset: [u32; 2],
    unrotated_size: [u32; 2],
    transform: Transform,
    preview: [u32; 2],
    targets: Vec<String>,
}

impl Capture {
    fn preview_image(&mut self, width: Option<u32>) -> RgbaImage {
        let w = self.native.width();
        let h = self.native.height();
        let preview = width.unwrap_or(w).min(w);
        self.preview = [
            preview,
            ((f64::from(h) * f64::from(preview) / f64::from(w)).round() as u32).max(1),
        ];
        if w == preview {
            return self.native.clone();
        }
        imageops::resize(
            &self.native,
            self.preview[0],
            self.preview[1],
            imageops::FilterType::Triangle,
        )
    }

    fn crop(&self, region: [u32; 4]) -> Result<(RgbaImage, [u32; 2]), Code> {
        let size = self.native.dimensions().into();
        let mapper = CoordinateMapper::new([0., 0.], 120, Transform::Normal, size, self.preview)
            .ok_or(Code::InvalidArgument)?;
        let [x, y, w, h] = mapper.native_region(region).ok_or(Code::InvalidArgument)?;
        Ok((
            imageops::crop_imm(&self.native, x, y, w, h).to_image(),
            [self.offset[0] + x, self.offset[1] + y],
        ))
    }
}

impl Session {
    fn capture(&self, id: &str) -> Result<&Capture, Code> {
        self.require("capture")?;
        let capture = self.images.capture(id)?;
        if capture.revision != self.revision || self.desktop.image_geometry().2 != capture.frame_id
        {
            return Err(Code::StaleFrame);
        }
        Ok(capture)
    }

    pub(super) fn resolve_mark(&self, mut args: Value) -> Response {
        if args.get("capture").is_none() && args.get("mark").is_none() {
            return Ok(args);
        }
        if args.get("ref").is_some() {
            return Err(Code::InvalidArgument);
        }
        let id = args["capture"].as_str().ok_or(Code::InvalidArgument)?;
        let index = args["mark"]
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .ok_or(Code::InvalidArgument)?;
        let target = self
            .capture(id)?
            .targets
            .get(index as usize)
            .ok_or(Code::NotFound)?;
        let map = args.as_object_mut().ok_or(Code::InvalidArgument)?;
        map.remove("capture");
        map.remove("mark");
        map.insert("ref".into(), Value::String(target.clone()));
        Ok(args)
    }

    fn source(&self, op: Op, opts: &Options) -> Result<CaptureSource, Code> {
        if op == Op::UiZoom {
            if opts.surface.is_some() || opts.max_width_px.is_some() {
                return Err(Code::InvalidArgument);
            }
            let parent = self.capture(opts.capture.as_deref().ok_or(Code::InvalidArgument)?)?;
            let (native, offset) = parent.crop(opts.region_px.ok_or(Code::InvalidArgument)?)?;
            return Ok(CaptureSource {
                native,
                offset,
                unrotated_size: parent.unrotated_size,
                transform: parent.transform,
            });
        }
        if opts.capture.is_some() || opts.max_width_px == Some(0) {
            return Err(Code::InvalidArgument);
        }
        if opts
            .surface
            .as_ref()
            .is_some_and(|s| s != &self.desktop.surface())
        {
            return Err(Code::NotFound);
        }
        let raw = self.desktop.pixels().map_err(|_| Code::Unavailable)?;
        let unrotated_size = raw.dimensions().into();
        let transform = self.desktop.transform();
        let transformed = transform::apply(raw, transform);
        let (native, offset) = crop_native(transformed, opts.region_px)?;
        Ok(CaptureSource {
            native,
            offset,
            unrotated_size,
            transform,
        })
    }

    pub(crate) fn image(&mut self, op: Op, mut args: Value) -> Result<Value, Failure> {
        self.require("capture")?;
        if op != Op::ImageRead
            && let Some(mode) = args.get("delivery")
            && Delivery::deserialize(mode).is_err()
        {
            return Err(Code::Unsupported.into());
        }
        if let command::Command::ImageRead(request) = Self::decode(op, &mut args)? {
            return self.images.read(request).map_err(Into::into);
        }
        let opts = Options::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        if opts.annotate.is_some() {
            self.require("inspect")?
        }
        let source = self.source(op, &opts)?;
        let (origin, scale_120, frame_id) = self.desktop.image_geometry();
        let transform = source.transform;
        let mut capture = self
            .images
            .next_capture(&self.id, self.revision, frame_id, source);
        let mut rendered = capture.preview_image(opts.max_width_px);
        let scale = f64::from(scale_120) / 120.;
        let marks = if let Some(annotation) = opts.annotate {
            Some(self.annotate(
                &mut capture,
                &mut rendered,
                &annotation,
                scale,
                opts.dry_run,
            )?)
        } else {
            None
        };
        let result = self.images.deliver(
            &capture,
            rendered,
            DeliveryOptions {
                virtual_ms: Some(self.desktop.now_ms),
                surface: self.desktop.surface(),
                origin,
                scale_120,
                transform,
                parent: opts.capture,
                mode: opts.delivery,
                marks,
            },
        )?;
        self.images.current = Some(capture);
        Ok(result)
    }
}

struct CaptureSource {
    native: RgbaImage,
    offset: [u32; 2],
    unrotated_size: [u32; 2],
    transform: Transform,
}

fn crop_native(image: RgbaImage, region: Option<[u32; 4]>) -> Result<(RgbaImage, [u32; 2]), Code> {
    let Some(region) = region else {
        return Ok((image, [0; 2]));
    };
    let size = image.dimensions().into();
    let mapper = CoordinateMapper::new([0., 0.], 120, Transform::Normal, size, size)
        .ok_or(Code::InvalidArgument)?;
    let [x, y, w, h] = mapper.native_region(region).ok_or(Code::InvalidArgument)?;
    Ok((imageops::crop_imm(&image, x, y, w, h).to_image(), [x, y]))
}

struct DeliveryOptions {
    virtual_ms: Option<u64>,
    surface: String,
    origin: [f64; 2],
    scale_120: u32,
    transform: Transform,
    parent: Option<String>,
    mode: Delivery,
    marks: Option<Value>,
}

impl Store {
    fn next_capture(
        &mut self,
        scope: &str,
        revision: u64,
        frame_id: u64,
        source: CaptureSource,
    ) -> Capture {
        self.serial += 1;
        Capture {
            window: None,
            id: format!("c{scope}-{}", self.serial),
            revision,
            frame_id,
            created: Instant::now(),
            native: source.native,
            offset: source.offset,
            unrotated_size: source.unrotated_size,
            transform: source.transform,
            preview: [0; 2],
            targets: Vec::new(),
            window_marks: WindowMarks::default(),
        }
    }

    pub(crate) fn png_bytes(&self, handle: &str) -> Option<&[u8]> {
        self.delivery.png_bytes(handle)
    }

    pub(crate) fn capture_meta(
        &self,
        id: &str,
        scale_120: u32,
    ) -> Option<crate::scenario::snap::CaptureMeta> {
        let capture = self.current.as_ref().filter(|c| c.id == id)?;
        Some(crate::scenario::snap::CaptureMeta {
            unrotated_size: capture.unrotated_size,
            native_size: capture.native.dimensions().into(),
            preview_size: capture.preview,
            offset_px: capture.offset,
            scale_120,
            transform: capture.transform,
        })
    }

    pub(crate) fn read(&mut self, request: command::ImageRead) -> Response {
        self.delivery.read(request)
    }

    pub(crate) fn window_image(
        &mut self,
        surface: String,
        revision: u64,
        frame_id: u64,
        pixels: RgbaImage,
        options: command::Screenshot,
        controls: Vec<ApplicationControl>,
    ) -> Result<Value, Failure> {
        let (native, offset) = crop_native(pixels, options.region_px)?;
        let unrotated_size = native.dimensions().into();
        let source = CaptureSource {
            native,
            offset,
            unrotated_size,
            transform: Transform::Normal,
        };
        let mut capture = self.next_capture(&surface, revision, frame_id, source);
        capture.window = Some(surface.clone());
        let mut rendered = capture.preview_image(options.max_width_px.map(Into::into));
        let marks = options
            .annotate
            .as_ref()
            .map(|opts| capture.application_overlay(&mut rendered, opts, controls))
            .transpose()?;
        let result = self.deliver(
            &capture,
            rendered,
            DeliveryOptions {
                virtual_ms: None,
                surface,
                origin: [0.; 2],
                scale_120: 120,
                transform: Transform::Normal,
                parent: None,
                mode: options.delivery,
                marks,
            },
        )?;
        self.current = Some(capture);
        Ok(result)
    }

    fn deliver(
        &mut self,
        capture: &Capture,
        rendered: RgbaImage,
        options: DeliveryOptions,
    ) -> Result<Value, Failure> {
        let DeliveryOptions {
            virtual_ms,
            surface,
            origin,
            scale_120,
            transform,
            parent,
            mode,
            marks,
        } = options;
        let scale = f64::from(scale_120) / 120.;
        let origin_logical = crop_origin_logical(capture, origin, scale_120, transform)?;
        let Capture { id, frame_id, .. } = capture;
        let mut png = Cursor::new(Vec::new());
        rendered
            .write_to(&mut png, ImageFormat::Png)
            .map_err(|_| Code::Internal)?;
        if let Some(map) = &marks {
            check_size(map)?;
        }
        self.delivery
            .deliver(mode, id, png.into_inner(), |descriptor| {
                let image = Image {
                    capture: id.clone(),
                    parent,
                    frame_id: *frame_id,
                    source_semantic_revision: capture.revision,
                    origin_logical,
                    scale_120,
                    scale,
                    transform,
                    preview_scale: Some(
                        f64::from(capture.preview[0]) / f64::from(capture.native.width()),
                    ),
                    size_px: rendered.dimensions().into(),
                    image: descriptor,
                };
                let mut result = super::fields(image)?;
                result["surface"] = json!(surface);
                if let Some(now) = virtual_ms {
                    result["virtual_ms"] = json!(now);
                }
                if let Some(marks) = marks {
                    result["control_map"] = marks;
                }
                Ok(result)
            })
    }
}

fn crop_origin_logical(
    capture: &Capture,
    origin: [f64; 2],
    scale_120: u32,
    transform: Transform,
) -> Result<[f64; 2], Code> {
    let scale = f64::from(scale_120) / 120.;
    let delta = if transform == Transform::Normal {
        capture.offset.map(f64::from)
    } else {
        let disp = transform::displayed_size(capture.unrotated_size, transform);
        let crop_size: [u32; 2] = capture.native.dimensions().into();
        if capture.offset == [0, 0] && crop_size == disp {
            return Ok(origin);
        }
        let full =
            CoordinateMapper::new([0.; 2], 120, transform, disp, disp).ok_or(Code::Internal)?;
        let crop = CoordinateMapper::new([0.; 2], 120, transform, crop_size, crop_size)
            .ok_or(Code::Internal)?;
        let full_px = full
            .pixel_center_logical(capture.offset)
            .ok_or(Code::Internal)?;
        let crop_px = crop.pixel_center_logical([0, 0]).ok_or(Code::Internal)?;
        std::array::from_fn(|i| full_px[i] - crop_px[i])
    };
    Ok(std::array::from_fn(|i| origin[i] + delta[i] / scale))
}

fn check_size(result: &Value) -> Result<(), Failure> {
    // Reserve the largest escaped request ID, reply envelope and newline.
    let bytes = serde_json::to_vec(result)
        .map_err(|_| Code::Internal)?
        .len()
        + 800;
    if bytes > MAX_REPLY_BYTES {
        return Err(Failure::Size {
            bytes,
            limit: MAX_REPLY_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Desktop;
    use crate::scenario::{Edge, Variant};
    use kylver_shell_harness::fixtures::FixtureProfile;

    #[test]
    fn vertical_bar_tag_strip_keeps_scaled_preview_mapping() {
        let hello = serde_json::from_value(json!({"version":1,"request":["inspect","capture"]}))
            .expect("hello");
        let (mut session, _) =
            Session::open(hello, &crate::session::OfflineOptions::default()).expect("open");
        session.desktop = Desktop::new(
            FixtureProfile::Rich,
            &Variant {
                id: "vertical".into(),
                size: [900, 1440],
                edge: Edge::Left,
                scale: 1.5,
                theme: None,
                launcher_pins: None,
                view: None,
                transform: Transform::Normal,
            },
        )
        .expect("side bar");
        let mut args = json!({"max_width_px":30});
        let plain = session
            .image(Op::UiScreenshot, args.clone())
            .ok()
            .expect("plain");
        args["annotate"] = json!({"mode":"accessibility"});
        let with_tags = session
            .image(Op::UiScreenshot, args)
            .ok()
            .expect("annotated");
        let map = &with_tags["control_map"];
        assert_eq!(map["content_size_px"], plain["size_px"]);
        assert_eq!(with_tags["preview_scale"], plain["preview_scale"]);
        assert_eq!(with_tags["size_px"][1], plain["size_px"][1]);
        let width = plain["size_px"][0].as_u64().expect("width");
        assert!(with_tags["size_px"][0].as_u64().expect("strip") > width);
        assert!(map["marks"][0]["tag_bounds_px"][0].as_u64().expect("x") >= width);
    }

    fn deliver_rotated_crop(transform: Transform, origin: [f64; 2], scale_120: u32) -> [f64; 2] {
        let mut store = Store::default();
        let mut capture = store.next_capture(
            "rot",
            1,
            1,
            CaptureSource {
                native: RgbaImage::new(50, 40),
                offset: [17, 29],
                unrotated_size: [200, 120],
                transform,
            },
        );
        let rendered = capture.preview_image(None);
        let reply = store
            .deliver(
                &capture,
                rendered,
                DeliveryOptions {
                    virtual_ms: None,
                    surface: "bar".into(),
                    origin,
                    scale_120,
                    transform,
                    parent: None,
                    mode: Delivery::Inline,
                    marks: None,
                },
            )
            .ok()
            .expect("delivered");
        serde_json::from_value(reply["origin_logical"].clone()).expect("origin_logical")
    }

    #[test]
    fn crop_origin_logical_inverts_rotated_offset() {
        let origin = [12.5, 34.0];
        let scale_120 = 180;
        let scale = f64::from(scale_120) / 120.;
        let unrotated = [200_u32, 120_u32];
        let offset = [17_u32, 29_u32];
        let crop_size = [50_u32, 40_u32];
        let probe = [11_u32, 23_u32];

        for (transform, expected_delta) in [
            (Transform::Rotate90, [200. - 29. - 40., 17.]),
            (Transform::Rotate180, [200. - 17. - 50., 120. - 29. - 40.]),
            (Transform::Rotate270, [29., 120. - 17. - 50.]),
        ] {
            let origin_logical = deliver_rotated_crop(transform, origin, scale_120);
            let expected = [
                origin[0] + expected_delta[0] / scale,
                origin[1] + expected_delta[1] / scale,
            ];
            let disp = transform::displayed_size(unrotated, transform);
            let full =
                CoordinateMapper::new(origin, scale_120, transform, disp, disp).expect("full");
            let crop =
                CoordinateMapper::new(origin_logical, scale_120, transform, crop_size, crop_size)
                    .expect("crop");
            let full_pt = full
                .pixel_center_logical([offset[0] + probe[0], offset[1] + probe[1]])
                .expect("full pt");
            let crop_pt = crop.pixel_center_logical(probe).expect("crop pt");
            for axis in 0..2 {
                assert!(
                    (origin_logical[axis] - expected[axis]).abs() < 1e-9,
                    "{transform:?} axis {axis}: {origin_logical:?} != {expected:?}"
                );
                assert!(
                    (full_pt[axis] - crop_pt[axis]).abs() < 1e-9,
                    "{transform:?} probe axis {axis}: {full_pt:?} != {crop_pt:?}"
                );
            }
        }
    }
}
