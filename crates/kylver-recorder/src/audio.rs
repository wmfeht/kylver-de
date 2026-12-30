// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use kylver_protocol::ipc::CaptureAudioMode;
use pipewire::channel as pw_channel;
use pipewire::context::ContextRc;
use pipewire::main_loop::MainLoopRc;
use pipewire::properties::PropertiesBox;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::audio::AudioFormat;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Pod, Property, PropertyFlags, Value};
use pipewire::spa::utils::{Direction, Id, SpaTypes};
use pipewire::stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState};
use tracing::{debug, warn};

use crate::libav;

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: usize = 2;
pub const AUDIO_CHUNK_FRAMES: usize = 1024;
pub const AUDIO_CHUNK_SAMPLES: usize = AUDIO_CHUNK_FRAMES * AUDIO_CHANNELS;
pub const DRIFT_COMPENSATION_THRESHOLD_MS: i64 = 20;
const MAX_RING_FRAMES: usize = AUDIO_SAMPLE_RATE as usize * 2;
const MAX_RING_SAMPLES: usize = MAX_RING_FRAMES * AUDIO_CHANNELS;
const MAX_COMPENSATION_SAMPLES: i64 = 960;

#[derive(Debug, Default)]
pub struct StereoStreamRing {
    samples: VecDeque<f32>,
}

impl StereoStreamRing {
    #[must_use]
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(AUDIO_CHUNK_SAMPLES * 4),
        }
    }

    pub fn push_interleaved(&mut self, data: &[f32]) {
        let aligned = data.len() - (data.len() % AUDIO_CHANNELS);
        if aligned == 0 {
            return;
        }
        if aligned >= MAX_RING_SAMPLES {
            self.samples.clear();
            let start = aligned - MAX_RING_SAMPLES;
            self.samples.extend(data[start..aligned].iter().copied());
            return;
        }
        let overflow = (self.samples.len() + aligned).saturating_sub(MAX_RING_SAMPLES);
        for _ in 0..overflow {
            let _ = self.samples.pop_front();
        }
        self.samples.extend(data[..aligned].iter().copied());
    }

    pub fn pop_into_or_silence(&mut self, out: &mut [f32]) {
        for slot in out.iter_mut() {
            *slot = self.samples.pop_front().unwrap_or(0.0);
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

#[derive(Debug)]
pub struct AudioMixer {
    mode: CaptureAudioMode,
    system: StereoStreamRing,
    mic: StereoStreamRing,
    system_active: bool,
    mic_active: bool,
    t0: Instant,
    frames_emitted: u64,
    scratch: Vec<f32>,
}

impl AudioMixer {
    #[must_use]
    pub fn new(mode: CaptureAudioMode, t0: Instant) -> Self {
        Self {
            mode,
            system: StereoStreamRing::new(),
            mic: StereoStreamRing::new(),
            system_active: false,
            mic_active: false,
            t0,
            frames_emitted: 0,
            scratch: vec![0.0; AUDIO_CHUNK_SAMPLES],
        }
    }

    #[must_use]
    pub const fn mode(&self) -> CaptureAudioMode {
        self.mode
    }

    pub fn set_system_active(&mut self, active: bool) {
        self.system_active = active;
        if !active {
            self.system.clear();
        }
    }

    pub fn set_mic_active(&mut self, active: bool) {
        self.mic_active = active;
        if !active {
            self.mic.clear();
        }
    }

    pub fn push_system_samples(&mut self, samples: &[f32]) {
        if self.system_active {
            self.system.push_interleaved(samples);
        }
    }

    pub fn push_mic_samples(&mut self, samples: &[f32]) {
        if self.mic_active {
            self.mic.push_interleaved(samples);
        }
    }

    #[must_use]
    pub fn due_chunks(&self, now: Instant) -> usize {
        let elapsed_us = now.saturating_duration_since(self.t0).as_micros();
        let target_frames =
            u64::try_from(elapsed_us.saturating_mul(u128::from(AUDIO_SAMPLE_RATE)) / 1_000_000)
                .unwrap_or(u64::MAX);
        if target_frames <= self.frames_emitted {
            return 0;
        }
        usize::try_from((target_frames - self.frames_emitted) / AUDIO_CHUNK_FRAMES as u64)
            .unwrap_or(4)
            .min(8)
    }

    pub fn mix_next_chunk(&mut self, out: &mut [f32], now: Instant) -> (i64, i32) {
        let len = out.len().min(AUDIO_CHUNK_SAMPLES);
        let dst = &mut out[..len];
        let tmp = &mut self.scratch[..len];

        match self.mode {
            CaptureAudioMode::None => dst.fill(0.0),
            CaptureAudioMode::System => {
                if self.system_active {
                    self.system.pop_into_or_silence(dst);
                } else {
                    dst.fill(0.0);
                }
            }
            CaptureAudioMode::Mic => {
                if self.mic_active {
                    self.mic.pop_into_or_silence(dst);
                } else {
                    dst.fill(0.0);
                }
            }
            CaptureAudioMode::Both => {
                // Substitute silence independently for any suspended or idle stream so Mic never blocks.
                if self.system_active {
                    self.system.pop_into_or_silence(dst);
                } else {
                    dst.fill(0.0);
                }
                if self.mic_active {
                    self.mic.pop_into_or_silence(tmp);
                    for (acc, sample) in dst.iter_mut().zip(tmp.iter().copied()) {
                        *acc = (*acc + sample).clamp(-1.0, 1.0);
                    }
                }
            }
        }

        let chunk_frames = (len / AUDIO_CHANNELS) as u64;
        let pts_us = i64::try_from(
            self.frames_emitted.saturating_mul(1_000_000) / u64::from(AUDIO_SAMPLE_RATE),
        )
        .unwrap_or(i64::MAX);
        self.frames_emitted = self.frames_emitted.saturating_add(chunk_frames);

        let compensation = self.compute_drift_compensation(now);
        (pts_us, compensation)
    }

    fn compute_drift_compensation(&self, now: Instant) -> i32 {
        let elapsed_us =
            i64::try_from(now.saturating_duration_since(self.t0).as_micros()).unwrap_or(i64::MAX);
        let expected_frames = elapsed_us.saturating_mul(i64::from(AUDIO_SAMPLE_RATE)) / 1_000_000;
        let emitted = i64::try_from(self.frames_emitted).unwrap_or(i64::MAX);
        let drift_frames = expected_frames.saturating_sub(emitted);
        let threshold_frames =
            i64::from(AUDIO_SAMPLE_RATE) * DRIFT_COMPENSATION_THRESHOLD_MS / 1000;
        if drift_frames.abs() <= threshold_frames {
            return 0;
        }
        let clamped = drift_frames.clamp(-MAX_COMPENSATION_SAMPLES, MAX_COMPENSATION_SAMPLES);
        i32::try_from(clamped).unwrap_or(0)
    }
}

pub struct AudioCaptureHandle {
    pub mixer: Arc<Mutex<AudioMixer>>,
    quit_tx: Option<pw_channel::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl AudioCaptureHandle {
    pub fn start(mode: CaptureAudioMode, t0: Instant) -> Self {
        let mixer = Arc::new(Mutex::new(AudioMixer::new(mode, t0)));
        if mode == CaptureAudioMode::None {
            return Self {
                mixer,
                quit_tx: None,
                worker: None,
            };
        }

        let (quit_tx, quit_rx) = pw_channel::channel::<()>();
        let mixer_thread = Arc::clone(&mixer);
        let worker = thread::Builder::new()
            .name("kylver-rec-audio".to_owned())
            .spawn(move || {
                libav::lower_process_nice(5);
                run_pipewire_audio_thread(mode, mixer_thread, quit_rx);
            })
            .ok();

        Self {
            mixer,
            quit_tx: worker.as_ref().map(|_| quit_tx),
            worker,
        }
    }

    pub fn drain_due(
        &self,
        now: Instant,
        mut emit: impl FnMut(&[f32], u32, i64, i32) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut buf = [0.0f32; AUDIO_CHUNK_SAMPLES];
        let count = {
            let guard = self.mixer.lock().unwrap_or_else(|e| e.into_inner());
            if guard.mode() == CaptureAudioMode::None {
                return Ok(());
            }
            guard.due_chunks(now)
        };
        for _ in 0..count {
            let (pts_us, compensation) = {
                let mut guard = self.mixer.lock().unwrap_or_else(|e| e.into_inner());
                guard.mix_next_chunk(&mut buf, now)
            };
            emit(&buf, AUDIO_CHUNK_FRAMES as u32, pts_us, compensation)?;
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.quit_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_audio_format_pod() -> Result<Vec<u8>, String> {
    let obj = Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property {
                key: FormatProperties::MediaType.as_raw(),
                flags: PropertyFlags::empty(),
                value: Value::Id(Id(MediaType::Audio.as_raw())),
            },
            Property {
                key: FormatProperties::MediaSubtype.as_raw(),
                flags: PropertyFlags::empty(),
                value: Value::Id(Id(MediaSubtype::Raw.as_raw())),
            },
            Property {
                key: FormatProperties::AudioFormat.as_raw(),
                flags: PropertyFlags::empty(),
                value: Value::Id(Id(AudioFormat::F32LE.as_raw())),
            },
            Property {
                key: FormatProperties::AudioRate.as_raw(),
                flags: PropertyFlags::empty(),
                value: Value::Int(AUDIO_SAMPLE_RATE as i32),
            },
            Property {
                key: FormatProperties::AudioChannels.as_raw(),
                flags: PropertyFlags::empty(),
                value: Value::Int(AUDIO_CHANNELS as i32),
            },
        ],
    };
    let mut out = Vec::with_capacity(256);
    PodSerializer::serialize(Cursor::new(&mut out), &Value::Object(obj))
        .map_err(|err| format!("failed to serialize PipeWire audio format pod: {err}"))?;
    Ok(out)
}

fn create_capture_stream(
    core: &pipewire::core::CoreRc,
    name: &'static str,
    capture_sink: bool,
    mixer: Arc<Mutex<AudioMixer>>,
) -> Result<(StreamRc, StreamListener<()>), String> {
    let mut props = PropertiesBox::new();
    props.insert(*pipewire::keys::MEDIA_TYPE, "Audio");
    props.insert(*pipewire::keys::MEDIA_CATEGORY, "Capture");
    props.insert(*pipewire::keys::MEDIA_ROLE, "Screen");
    if capture_sink {
        props.insert(*pipewire::keys::STREAM_CAPTURE_SINK, "true");
    }

    let stream = StreamRc::new(core.clone(), name, props)
        .map_err(|err| format!("pw_stream_new({name}) failed: {err}"))?;

    let mixer_state = Arc::clone(&mixer);
    let mixer_proc = Arc::clone(&mixer);
    let listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_stream: &Stream, _ud, _old, new| {
            let active = matches!(new, StreamState::Streaming);
            let mut guard = mixer_state.lock().unwrap_or_else(|e| e.into_inner());
            if capture_sink {
                guard.set_system_active(active);
            } else {
                guard.set_mic_active(active);
            }
            debug!(
                stream = name,
                ?new,
                active,
                "PipeWire audio stream state changed"
            );
        })
        .process(move |stream_ref: &Stream, _ud| {
            let Some(mut buffer) = stream_ref.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let chunk = data.chunk();
            let offset = chunk.offset() as usize;
            let size = chunk.size() as usize;
            let Some(bytes) = data.data() else {
                return;
            };
            let end = offset.saturating_add(size).min(bytes.len());
            if end <= offset {
                return;
            }
            let slice = &bytes[offset..end];
            let frame_bytes = std::mem::size_of::<f32>() * AUDIO_CHANNELS;
            let usable = slice.len() - (slice.len() % frame_bytes);
            if usable == 0 {
                return;
            }
            let mut floats = Vec::with_capacity(usable / 4);
            for &chunk4 in slice[..usable].as_chunks::<4>().0 {
                floats.push(f32::from_le_bytes(chunk4));
            }
            let mut guard = mixer_proc.lock().unwrap_or_else(|e| e.into_inner());
            if capture_sink {
                guard.push_system_samples(&floats);
            } else {
                guard.push_mic_samples(&floats);
            }
        })
        .register()
        .map_err(|err| format!("failed to register PipeWire listener ({name}): {err}"))?;

    let pod_bytes = build_audio_format_pod()?;
    let pod = Pod::from_bytes(&pod_bytes)
        .ok_or_else(|| "serialized audio format pod is invalid".to_owned())?;
    let mut params = [pod];
    let flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    stream
        .connect(Direction::Input, None, flags, &mut params)
        .map_err(|err| format!("pw_stream_connect({name}) failed: {err}"))?;
    Ok((stream, listener))
}

fn run_pipewire_audio_thread(
    mode: CaptureAudioMode,
    mixer: Arc<Mutex<AudioMixer>>,
    quit_rx: pw_channel::Receiver<()>,
) {
    pipewire::init();
    let Ok(mainloop) = MainLoopRc::new(None) else {
        warn!("PipeWire MainLoop unavailable; continuing with silent audio track");
        return;
    };
    let Ok(context) = ContextRc::new(&mainloop, None) else {
        warn!("PipeWire Context unavailable; continuing with silent audio track");
        return;
    };
    let Ok(core) = context.connect_rc(None) else {
        warn!("PipeWire daemon unreachable; continuing with silent audio track");
        return;
    };

    let mut active_streams: Vec<(StreamRc, StreamListener<()>)> = Vec::new();
    if matches!(mode, CaptureAudioMode::System | CaptureAudioMode::Both) {
        match create_capture_stream(&core, "kylver-recorder-system", true, Arc::clone(&mixer)) {
            Ok(pair) => active_streams.push(pair),
            Err(err) => {
                warn!(error = %err, "system monitor audio stream unavailable; substituting silence");
            }
        }
    }
    if matches!(mode, CaptureAudioMode::Mic | CaptureAudioMode::Both) {
        match create_capture_stream(&core, "kylver-recorder-mic", false, Arc::clone(&mixer)) {
            Ok(pair) => active_streams.push(pair),
            Err(err) => {
                warn!(error = %err, "microphone audio stream unavailable; substituting silence");
            }
        }
    }

    let ml_quit = mainloop.clone();
    let _receiver = quit_rx.attach(mainloop.loop_(), move |_| {
        ml_quit.quit();
    });

    mainloop.run();
    drop(active_streams);
}

#[cfg(test)]
fn drift_exceeds_threshold(expected_samples: i64, emitted_samples: i64) -> bool {
    let threshold = i64::from(AUDIO_SAMPLE_RATE) * DRIFT_COMPENSATION_THRESHOLD_MS / 1000;
    expected_samples.saturating_sub(emitted_samples).abs() > threshold
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn both_mode_substitutes_silence_when_monitor_is_suspended() {
        let t0 = Instant::now();
        let mut mixer = AudioMixer::new(CaptureAudioMode::Both, t0);
        mixer.set_system_active(false);
        mixer.set_mic_active(true);

        let mic_signal: Vec<f32> = (0..AUDIO_CHUNK_SAMPLES)
            .map(|i| if i % 2 == 0 { 0.25 } else { -0.25 })
            .collect();
        mixer.push_mic_samples(&mic_signal);

        let mut out = vec![0.0f32; AUDIO_CHUNK_SAMPLES];
        let (pts_us, compensation) = mixer.mix_next_chunk(&mut out, t0 + Duration::from_millis(22));
        assert_eq!(pts_us, 0);
        assert_eq!(compensation, 0);
        assert_eq!(out, mic_signal);

        // Next chunk with both streams dry outputs pure silence without deadlocking.
        let (pts2, _) = mixer.mix_next_chunk(&mut out, t0 + Duration::from_millis(44));
        assert_eq!(pts2, 21_333);
        assert!(out.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn both_mode_mixes_and_clamps_system_and_mic() {
        let t0 = Instant::now();
        let mut mixer = AudioMixer::new(CaptureAudioMode::Both, t0);
        mixer.set_system_active(true);
        mixer.set_mic_active(true);

        mixer.push_system_samples(&[0.8, -0.9, 0.2, -0.3]);
        mixer.push_mic_samples(&[0.7, -0.5, 0.3, 0.1]);

        let mut out = [0.0f32; 4];
        let _ = mixer.mix_next_chunk(&mut out, t0);
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!((out[1] - (-1.0)).abs() < 1e-6);
        assert!((out[2] - 0.5).abs() < 1e-6);
        assert!((out[3] - (-0.2)).abs() < 1e-6);
    }

    #[test]
    fn drift_compensation_triggers_only_above_20ms() {
        let t0 = Instant::now();
        let mut mixer = AudioMixer::new(CaptureAudioMode::Mic, t0);
        let mut out = [0.0f32; AUDIO_CHUNK_SAMPLES];

        // 10 ms ahead: below threshold -> zero compensation.
        let (_, comp_small) = mixer.mix_next_chunk(&mut out, t0 + Duration::from_millis(30));
        assert_eq!(comp_small, 0);

        // 100 ms ahead: above 20 ms threshold -> positive bounded compensation.
        let (_, comp_large) = mixer.mix_next_chunk(&mut out, t0 + Duration::from_millis(140));
        assert!(comp_large > 0);
        assert!(comp_large as i64 <= MAX_COMPENSATION_SAMPLES);
        assert!(drift_exceeds_threshold(4800, 3000));
        assert!(!drift_exceeds_threshold(4800, 4000));
    }

    #[test]
    fn due_chunks_tracks_monotonic_sample_clock() {
        let t0 = Instant::now();
        let mixer = AudioMixer::new(CaptureAudioMode::System, t0);
        assert_eq!(mixer.due_chunks(t0), 0);
        assert_eq!(mixer.due_chunks(t0 + Duration::from_millis(22)), 1);
        assert_eq!(mixer.due_chunks(t0 + Duration::from_millis(50)), 2);
    }
}
