// SPDX-License-Identifier: MIT

use super::super::AsyncCaptureCompletion;
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Instant,
};

pub(super) struct RecordingWorker {
    pub(super) output_path: PathBuf,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) encoder: String,
    pub(super) is_hdr10: bool,
    pub(super) started_at: Instant,
    pub(super) frames_written: Arc<AtomicU64>,
    pub(super) alive: Arc<AtomicBool>,
    pub(super) tx_done: mpsc::Sender<AsyncCaptureCompletion>,
}

impl RecordingWorker {
    pub(super) fn spawn(
        self,
        child: Option<Child>,
        frames: mpsc::Receiver<Vec<u8>>,
    ) -> Result<JoinHandle<()>, String> {
        match child {
            None => thread::Builder::new()
                .name("kylver-rec-headless".to_owned())
                .spawn(move || self.headless(frames))
                .map_err(|err| format!("failed to spawn headless recorder thread: {err}")),
            Some(child) => thread::Builder::new()
                .name("kylver-ffmpeg-pipe".to_owned())
                .spawn(move || self.ffmpeg(child, frames))
                .map_err(|err| format!("failed to spawn ffmpeg writer thread: {err}")),
        }
    }

    fn headless(self, frame_rx: mpsc::Receiver<Vec<u8>>) {
        let Self {
            output_path: out_path,
            width,
            height,
            started_at,
            frames_written: frames_counter,
            alive: alive_flag,
            tx_done,
            ..
        } = self;

        let mut count = 0_u64;
        while let Ok(_frame) = frame_rx.recv() {
            count += 1;
            frames_counter.store(count, Ordering::Relaxed);
        }
        alive_flag.store(false, Ordering::Relaxed);
        let _ = fs::write(
            &out_path,
            format!("kylver-headless-recording {width}x{height} frames={count}\n"),
        );
        let duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(0);
        let _ = tx_done.send(AsyncCaptureCompletion::RecordingFinished {
            path: out_path.to_string_lossy().into_owned(),
            duration_ms,
            frames: count,
            width,
            height,
            encoder: self.encoder,
            is_hdr10: self.is_hdr10,
            error: None,
        });
    }

    fn ffmpeg(self, mut child: Child, frame_rx: mpsc::Receiver<Vec<u8>>) {
        let Self {
            output_path,
            width,
            height,
            encoder,
            is_hdr10,
            started_at,
            frames_written,
            alive,
            tx_done,
        } = self;

        let mut stdin = child.stdin.take();
        let mut count = 0_u64;
        let mut write_err: Option<String> = None;

        while let Ok(frame) = frame_rx.recv() {
            let Some(pipe) = stdin.as_mut() else {
                break;
            };
            if let Err(err) = pipe.write_all(&frame) {
                write_err = Some(format!("ffmpeg pipe write failed: {err}"));
                break;
            }
            count += 1;
            frames_written.store(count, Ordering::Relaxed);
        }

        // Close stdin so ffmpeg flushes and finalizes the MP4 container cleanly.
        drop(stdin);
        let output = child.wait_with_output();
        alive.store(false, Ordering::Relaxed);

        let duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(0);

        let final_error = writer_error(output, write_err);
        let _ = tx_done.send(AsyncCaptureCompletion::RecordingFinished {
            path: output_path.to_string_lossy().into_owned(),
            duration_ms,
            frames: count,
            width,
            height,
            encoder,
            is_hdr10,
            error: final_error,
        });
    }
}

fn writer_error(
    output: std::io::Result<std::process::Output>,
    write_err: Option<String>,
) -> Option<String> {
    match output {
        Ok(out) if out.status.success() => write_err,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Some(if stderr.is_empty() {
                format!("ffmpeg exited with status {}", out.status)
            } else {
                format!("ffmpeg failed: {stderr}")
            })
        }
        Err(err) => Some(format!("failed to wait on ffmpeg: {err}")),
    }
}
