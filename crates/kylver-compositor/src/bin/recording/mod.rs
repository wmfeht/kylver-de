// SPDX-License-Identifier: MIT

mod encoder;

use std::{
    path::Path,
    sync::mpsc::{self, RecvTimeoutError},
    thread::{Scope, ScopedJoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use image::{
    RgbaImage,
    imageops::{self, FilterType},
};
use kylver_compositor::{HeadlessHandle, backend::headless::RecordingFrame};

use encoder::Encoder;

const BLACK: [u8; 4] = [0, 0, 0, 255];
const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;
const FPS: u32 = 10;
const PERIOD: Duration = Duration::from_millis(1000 / FPS as u64);
const MAX_FRAMES: u32 = 300 * FPS;

pub(super) struct Recording<'a> {
    stop: mpsc::Sender<()>,
    worker: ScopedJoinHandle<'a, Result<u32>>,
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

    pub(super) fn finish(self) -> Result<u32> {
        let _ = self.stop.send(());
        self.worker
            .join()
            .map_err(|_| anyhow::anyhow!("recording worker failed"))?
    }
}

fn composite_over_black(pixels: &mut RgbaImage) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
}

fn render(canvas: &mut RgbaImage, frame: RecordingFrame) {
    canvas.as_chunks_mut::<4>().0.fill(BLACK);
    if let RecordingFrame::Pixels(pixels) = frame {
        let scale = (f64::from(WIDTH) / f64::from(pixels.width()))
            .min(f64::from(HEIGHT) / f64::from(pixels.height()));
        let width = (f64::from(pixels.width()) * scale).round().max(1.) as u32;
        let height = (f64::from(pixels.height()) * scale).round().max(1.) as u32;
        let mut resized = imageops::resize(&pixels, width, height, FilterType::Nearest);
        composite_over_black(&mut resized);
        imageops::replace(
            canvas,
            &resized,
            i64::from((WIDTH - width) / 2),
            i64::from((HEIGHT - height) / 2),
        );
    }
}

fn record(
    mut encoder: Encoder,
    mut frame: RecordingFrame,
    stop: mpsc::Receiver<()>,
    sample: impl Fn() -> Result<RecordingFrame>,
) -> Result<u32> {
    let start = Instant::now();
    let mut canvas = RgbaImage::new(WIDTH, HEIGHT);
    let mut count = 0;
    loop {
        ensure!(count < MAX_FRAMES, "recording exceeded 300 seconds");
        render(&mut canvas, frame);
        encoder.write(canvas.as_raw())?;
        count += 1;
        let next = start + PERIOD * count;
        let remaining = next.saturating_duration_since(Instant::now());
        match stop.recv_timeout(remaining) {
            Err(RecvTimeoutError::Timeout) => {
                ensure!(
                    next.elapsed() < Duration::from_secs(1),
                    "video capture fell behind"
                );
                frame = sample().context("sample window")?;
            }
            _ => break,
        }
    }
    encoder.finish()?;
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
