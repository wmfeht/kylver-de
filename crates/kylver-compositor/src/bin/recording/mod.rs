// SPDX-License-Identifier: MIT

mod encoder;

use std::{
    path::Path,
    sync::mpsc::{self, RecvTimeoutError},
    thread::{Scope, ScopedJoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use image::RgbaImage;
use kylver_compositor::{HeadlessHandle, backend::headless::RecordingFrame};

use encoder::Encoder;

const BLACK: [u8; 4] = [0, 0, 0, 255];
const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;
const FPS: u32 = 10;
const PERIOD: Duration = Duration::from_millis(1000 / FPS as u64);
const MAX_FRAMES: u32 = 300 * FPS;

type RecordingResult = Result<u32, &'static str>;

pub(super) struct Recording<'a> {
    stop: mpsc::Sender<()>,
    worker: ScopedJoinHandle<'a, RecordingResult>,
}

impl<'a> Recording<'a> {
    pub(super) fn start(
        scope: &'a Scope<'a, '_>,
        host: &'a HeadlessHandle,
        path: &Path,
        roots: Vec<u64>,
    ) -> Result<Self> {
        let first = host.recording_frame(&roots)?;
        ensure!(
            !matches!(first, RecordingFrame::Unbound),
            "invalid recording targets"
        );
        let encoder = Encoder::start(path)?;
        let (stop, rx) = mpsc::channel();
        let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
            record(encoder, first, rx, || host.recording_frame(&roots))
        })?;
        Ok(Self { stop, worker })
    }

    pub(super) fn finish(self) -> RecordingResult {
        let _ = self.stop.send(());
        self.worker.join().map_err(|_| "worker failed")?
    }
}

fn over_black(mut pixel: [u8; 4]) -> [u8; 4] {
    let alpha = u16::from(pixel[3]);
    if alpha != 255 {
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
        pixel[3] = 255;
    }
    pixel
}

fn nearest(index: usize, source: usize, target: usize) -> usize {
    (index * 2 + 1) * source / (target * 2)
}

fn render(canvas: &mut RgbaImage, frame: RecordingFrame) {
    let destination = canvas.as_chunks_mut::<4>().0;
    destination.fill(BLACK);
    let RecordingFrame::Pixels(pixels) = frame else {
        return;
    };
    if pixels.width() == 0 || pixels.height() == 0 {
        return;
    }
    let scale = (f64::from(WIDTH) / f64::from(pixels.width()))
        .min(f64::from(HEIGHT) / f64::from(pixels.height()));
    let width = (f64::from(pixels.width()) * scale).round().max(1.) as usize;
    let height = (f64::from(pixels.height()) * scale).round().max(1.) as usize;

    let x = (WIDTH as usize - width) / 2;
    let y = (HEIGHT as usize - height) / 2;
    // Fuse nearest-neighbor scaling and alpha composition to stay within the debug frame budget.
    let rows = destination.as_chunks_mut::<{ WIDTH as usize }>().0;
    let source = pixels.as_chunks::<4>().0;
    for (i, row) in rows[y..y + height].iter_mut().enumerate() {
        let first = nearest(i, pixels.height() as usize, height) * pixels.width() as usize;
        for (j, target) in row[x..x + width].iter_mut().enumerate() {
            *target = over_black(source[first + nearest(j, pixels.width() as usize, width)]);
        }
    }
}

fn record(
    mut encoder: Encoder,
    mut frame: RecordingFrame,
    stop: mpsc::Receiver<()>,
    sample: impl Fn() -> Result<RecordingFrame>,
) -> RecordingResult {
    let start = Instant::now();
    let mut canvas = RgbaImage::new(WIDTH, HEIGHT);
    let mut count = 0;
    loop {
        if count >= MAX_FRAMES {
            return Err("exceeded 300 seconds");
        }
        render(&mut canvas, frame);
        encoder
            .write(canvas.as_raw())
            .map_err(|_| "encoder write failed")?;
        count += 1;
        let next = start + PERIOD * count;
        let remaining = next.saturating_duration_since(Instant::now());
        let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(remaining) else {
            break;
        };
        if next.elapsed() >= Duration::from_secs(1) {
            return Err("video capture fell behind");
        }
        frame = sample().map_err(|_| "window sampling failed")?;
    }
    encoder
        .finish()
        .map_err(|_| "encoder finalization failed")?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> RecordingFrame {
        RecordingFrame::Pixels(RgbaImage::from_pixel(10, 10, image::Rgba([255; 4])))
    }

    #[test]
    fn recording_composites_straight_alpha_over_black() {
        let pixels = RgbaImage::from_fn(4, 1, |x, _| {
            image::Rgba([255, 0, 0, [0, 1, 128, 255][x as usize]])
        });
        let mut canvas = RgbaImage::new(WIDTH, HEIGHT);
        render(&mut canvas, RecordingFrame::Pixels(pixels));
        for (i, red) in [0, 1, 128, 255].into_iter().enumerate() {
            let x = (2 * i as u32 + 1) * WIDTH / 8;
            assert_eq!(canvas[(x, HEIGHT / 2)].0, [red, 0, 0, 255]);
        }
    }

    #[test]
    fn recording_downsamples_at_pixel_centers_and_letterboxes() {
        let mut canvas = RgbaImage::new(WIDTH, HEIGHT);
        let mut pixels = RgbaImage::new(WIDTH * 2, HEIGHT);
        pixels[(0, 0)] = image::Rgba([255; 4]);
        pixels[(1, 1)] = image::Rgba([255, 0, 0, 128]);
        pixels[(WIDTH * 2 - 1, HEIGHT - 1)] = image::Rgba([0, 255, 0, 255]);
        render(&mut canvas, RecordingFrame::Pixels(pixels));
        assert_eq!(canvas[(0, 134)].0, BLACK);
        assert_eq!(canvas[(0, 135)].0, [128, 0, 0, 255]);
        assert_eq!(canvas[(959, 404)].0, [0, 255, 0, 255]);
        assert_eq!(canvas[(959, 405)].0, BLACK);
    }

    #[test]
    fn recording_blackens_ambiguous_frames_and_preserves_aspect() {
        let mut canvas = RgbaImage::new(WIDTH, HEIGHT);
        for invalid in [RecordingFrame::Blocked, RecordingFrame::Unbound] {
            render(&mut canvas, image());
            assert_eq!(canvas[(209, 0)].0, BLACK);
            assert_eq!(canvas[(210, 0)].0, [255; 4]);
            assert_eq!(canvas[(749, 539)].0, [255; 4]);
            assert_eq!(canvas[(750, 539)].0, BLACK);
            render(&mut canvas, invalid);
            assert!(canvas.pixels().all(|p| p.0 == BLACK));
        }
    }

    #[test]
    #[ignore = "requires FFmpeg with libx264 and FFprobe"]
    fn recording_flushes_the_encoder_on_disconnect() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("temporary directory");
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700))
            .expect("private");
        let path = tmp.path().join("demo.mp4");
        let encoder = Encoder::start(&path).expect("encoder");
        let (tx, rx) = mpsc::channel();
        drop(tx);
        assert_eq!(
            record(encoder, image(), rx, || panic!("extra frame")).expect("record"),
            1
        );
        let probe = std::process::Command::new("/usr/bin/ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,width,height",
                "-of",
                "csv=p=0",
            ])
            .arg(&path)
            .output()
            .expect("ffprobe");
        assert!(probe.status.success());
        assert_eq!(probe.stdout, b"h264,960,540\n");
    }
}
