// SPDX-License-Identifier: MIT

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kylver_services::pipewire::{PipeWireService, PipeWireSnapshot};
use serde_json::{Value, json};
use tempfile::TempDir;

const WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const SETTLE_WAIT: Duration = Duration::from_millis(260);
const POLL_STEP: Duration = Duration::from_millis(5);

pub(super) struct MonitorProbe {
    _tmp: TempDir,
    service: PipeWireService,
    rt: tokio::runtime::Runtime,
    fifo_writer: Option<File>,
    running: Arc<AtomicBool>,
    handle: Option<tokio::task::JoinHandle<()>>,
    dump_log: PathBuf,
    wpctl_log: PathBuf,
    fail_flag: PathBuf,
    dump_script: PathBuf,
    ok_wpctl: PathBuf,
    updates: Arc<Mutex<Vec<PipeWireSnapshot>>>,
    last_vol: f64,
    last_muted: bool,
    sentinel_flip: bool,
    last_desc: String,
    initialized: bool,
}

impl Drop for MonitorProbe {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        self.service.stop();
        drop(self.fifo_writer.take());
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn write_exec_script(path: &Path, body: &str) -> Result<(), String> {
    fs::write(path, body).map_err(|e| format!("write {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn initial_objects(vol: f64, muted: bool, desc: &str) -> Vec<Value> {
    vec![
        json!({
            "id": 40,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "sink.speakers",
                    "node.description": desc,
                    "media.class": "Audio/Sink",
                    "object.serial": 1040
                },
                "params": {
                    "Props": [{ "mute": muted, "channelVolumes": [vol, vol] }]
                }
            }
        }),
        json!({
            "id": 50,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "source.mic",
                    "node.description": "Mic",
                    "media.class": "Audio/Source",
                    "object.serial": 1050
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [1.0] }]
                }
            }
        }),
        json!({
            "id": 60,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "firefox-audio",
                    "node.description": "Music",
                    "media.class": "Stream/Output/Audio",
                    "application.name": "Firefox",
                    "application.id": "org.mozilla.firefox",
                    "media.role": "Music",
                    "object.serial": 1060
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [0.512, 0.512] }]
                }
            }
        }),
    ]
}

impl MonitorProbe {
    pub(super) fn start() -> Result<Self, String> {
        let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let fifo_path = tmp.path().join("pw-monitor.fifo");
        let status = Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .map_err(|e| format!("mkfifo: {e}"))?;
        if !status.success() {
            return Err(format!("mkfifo failed with {status}"));
        }
        let dump_log = tmp.path().join("dump_count");
        let wpctl_log = tmp.path().join("wpctl_count");
        let fail_flag = tmp.path().join("wpctl_should_fail");
        let dump_script = tmp.path().join("pw-dump");
        let wpctl_script = tmp.path().join("wpctl");
        let ok_wpctl = tmp.path().join("wpctl-ok");

        write_exec_script(
            &dump_script,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--monitor\" ]; then\n  exec cat \"{}\"\nfi\necho x >> \"{}\"\necho '[]'\n",
                fifo_path.display(),
                dump_log.display()
            ),
        )?;
        write_exec_script(
            &wpctl_script,
            &format!(
                "#!/bin/sh\nif [ -f \"{}\" ]; then\n  echo fail >> \"{}\"\n  exit 1\nfi\necho ok >> \"{}\"\nexit 0\n",
                fail_flag.display(),
                wpctl_log.display(),
                wpctl_log.display()
            ),
        )?;
        write_exec_script(&ok_wpctl, "#!/bin/sh\nexit 0\n")?;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("monitor tokio rt: {e}"))?;
        let service = PipeWireService::offline_with_programs(
            dump_script.to_string_lossy(),
            wpctl_script.to_string_lossy(),
        );
        let running = Arc::new(AtomicBool::new(true));
        let updates = Arc::new(Mutex::new(Vec::new()));
        let updates_cb = Arc::clone(&updates);
        let handle = service.start(rt.handle(), Arc::clone(&running), move |snap| {
            updates_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(snap);
        });
        let fifo_writer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo_path)
            .map_err(|e| format!("open fifo: {e}"))?;

        let mut probe = Self {
            _tmp: tmp,
            service,
            rt,
            fifo_writer: Some(fifo_writer),
            running,
            handle: Some(handle),
            dump_log,
            wpctl_log,
            fail_flag,
            dump_script,
            ok_wpctl,
            updates,
            last_vol: 0.512,
            last_muted: false,
            sentinel_flip: false,
            last_desc: "Desc A".to_owned(),
            initialized: false,
        };
        probe.ensure_initial()?;
        Ok(probe)
    }

    fn send_batch(&mut self, batch: &[Value]) -> Result<(), String> {
        let mut line = serde_json::to_string(batch).map_err(|e| format!("serialize batch: {e}"))?;
        line.push('\n');
        let writer = self
            .fifo_writer
            .as_mut()
            .ok_or_else(|| "fifo writer closed".to_owned())?;
        writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| format!("write fifo: {e}"))
    }

    fn take_updates(&self) -> Vec<PipeWireSnapshot> {
        let mut guard = self
            .updates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    fn wait_for_desc(&self, expected_desc: &str) -> Result<Vec<PipeWireSnapshot>, String> {
        let deadline = Instant::now() + WAIT_TIMEOUT;
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            seen.extend(self.take_updates());
            if seen.iter().any(|snap| {
                snap.sinks
                    .iter()
                    .any(|s| s.id == 40 && s.description == expected_desc)
            }) {
                thread::sleep(Duration::from_millis(15));
                seen.extend(self.take_updates());
                return Ok(seen);
            }
            thread::sleep(POLL_STEP);
        }
        Err(format!(
            "timed out waiting for monitor snapshot with description {expected_desc:?} (saw {} updates)",
            seen.len()
        ))
    }

    fn ensure_initial(&mut self) -> Result<(), String> {
        if self.initialized {
            return Ok(());
        }
        let batch = initial_objects(self.last_vol, self.last_muted, &self.last_desc);
        self.send_batch(&batch)?;
        let seen = self.wait_for_desc(&self.last_desc)?;
        let snap = seen
            .last()
            .ok_or_else(|| "initial monitor batch emitted no snapshot".to_owned())?;
        if !self.service.is_monitor_active() {
            return Err("monitor_active remained false after initial batch".to_owned());
        }
        let stream = snap
            .streams
            .iter()
            .find(|s| s.id == 60)
            .ok_or_else(|| "stream 60 missing in monitor snapshot".to_owned())?;
        if stream.app_id.as_deref() != Some("org.mozilla.firefox")
            || stream.media_role.as_deref() != Some("Music")
        {
            return Err(format!(
                "stream 60 missing app_id/media_role in monitor snapshot: {stream:?}"
            ));
        }
        self.initialized = true;
        Ok(())
    }

    fn next_sentinel_desc(&mut self) -> String {
        self.sentinel_flip = !self.sentinel_flip;
        let desc = if self.sentinel_flip {
            "Desc B"
        } else {
            "Desc A"
        };
        self.last_desc = desc.to_owned();
        self.last_desc.clone()
    }

    pub(super) fn check_noop_batch(&mut self, variant: u8) -> Result<(), (String, String)> {
        let _ = self.take_updates();
        let noop = match variant % 4 {
            0 => initial_objects(self.last_vol, self.last_muted, &self.last_desc),
            1 => vec![json!({
                "id": 40,
                "info": {
                    "params": {
                        "Props": [{ "mute": self.last_muted, "channelVolumes": [self.last_vol, self.last_vol] }]
                    }
                }
            })],
            2 => vec![json!({
                "id": 40,
                "info": { "props": { "nonexistent.temp": null } }
            })],
            _ => vec![json!({
                "id": 900,
                "type": "PipeWire:Interface:Port",
                "info": { "props": { "port.name": "ignored" } }
            })],
        };
        let next_desc = self.next_sentinel_desc();
        let sentinel = vec![json!({
            "id": 40,
            "info": { "props": { "node.description": next_desc } }
        })];
        self.send_batch(&noop)
            .map_err(|e| ("monitor-noop-send".to_owned(), e))?;
        self.send_batch(&sentinel)
            .map_err(|e| ("monitor-sentinel-send".to_owned(), e))?;
        let seen = self
            .wait_for_desc(&next_desc)
            .map_err(|e| ("monitor-sentinel-wait".to_owned(), e))?;
        if seen.len() != 1 {
            return Err((
                "monitor-noop-suppressed".to_owned(),
                format!(
                    "expected exactly 1 callback for noop variant {variant} + sentinel, got {}",
                    seen.len()
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn check_volume_patch(
        &mut self,
        volume_milli: u16,
        muted: bool,
    ) -> Result<(), (String, String)> {
        let _ = self.take_updates();
        let vol = (f64::from(volume_milli) / 1000.0).clamp(0.0, 1.5);
        let unchanged = (vol - self.last_vol).abs() < f64::EPSILON && muted == self.last_muted;
        let patch = vec![json!({
            "id": 40,
            "info": {
                "params": {
                    "Props": [{ "mute": muted, "channelVolumes": [vol, vol] }]
                }
            }
        })];
        self.send_batch(&patch)
            .map_err(|e| ("monitor-vol-send".to_owned(), e))?;
        let next_desc = self.next_sentinel_desc();
        let sentinel = vec![json!({
            "id": 40,
            "info": { "props": { "node.description": next_desc } }
        })];
        self.send_batch(&sentinel)
            .map_err(|e| ("monitor-vol-sentinel".to_owned(), e))?;
        let seen = self
            .wait_for_desc(&next_desc)
            .map_err(|e| ("monitor-vol-wait".to_owned(), e))?;
        let expected_len = if unchanged { 1 } else { 2 };
        if seen.len() != expected_len {
            return Err((
                "monitor-vol-callback-count".to_owned(),
                format!(
                    "volume patch (unchanged={unchanged}, vol={vol}, muted={muted}) emitted {} callbacks, expected {expected_len}",
                    seen.len()
                ),
            ));
        }
        self.last_vol = vol;
        self.last_muted = muted;
        Ok(())
    }

    pub(super) fn check_optimistic_volume_write(
        &mut self,
        fail_wpctl: bool,
        volume_milli: u16,
    ) -> Result<(), (String, String)> {
        if !self.service.is_monitor_active() {
            return Err((
                "monitor-still-active".to_owned(),
                "expected monitor_active=true before optimistic volume write".to_owned(),
            ));
        }
        if fail_wpctl {
            fs::write(&self.fail_flag, b"1")
                .map_err(|e| ("monitor-fail-flag".to_owned(), format!("{e}")))?;
        } else {
            let _ = fs::remove_file(&self.fail_flag);
        }
        let dumps_before = count_lines(&self.dump_log);
        let wpctl_before = count_lines(&self.wpctl_log);
        let vol = (f64::from(volume_milli) / 1000.0).clamp(0.0, 1.5);
        let _ = self
            .service
            .set_volume_optimistic(self.rt.handle(), 40, vol);

        let deadline = Instant::now() + WAIT_TIMEOUT;
        while Instant::now() < deadline && count_lines(&self.wpctl_log) <= wpctl_before {
            thread::sleep(POLL_STEP);
        }
        if count_lines(&self.wpctl_log) <= wpctl_before {
            return Err((
                "wpctl-invoked".to_owned(),
                "optimistic volume writer did not invoke wpctl before timeout".to_owned(),
            ));
        }
        thread::sleep(SETTLE_WAIT);
        let dumps_after = count_lines(&self.dump_log);
        let _ = fs::remove_file(&self.fail_flag);

        if !fail_wpctl && dumps_after != dumps_before {
            return Err((
                "monitor-active-skips-refresh".to_owned(),
                format!(
                    "successful volume write with monitor active ran pw-dump ({dumps_before} -> {dumps_after})"
                ),
            ));
        }
        if fail_wpctl && dumps_after <= dumps_before {
            return Err((
                "monitor-active-error-triggers-refresh".to_owned(),
                format!(
                    "failed volume write with monitor active skipped pw-dump ({dumps_before} -> {dumps_after})"
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn check_optimistic_volume_inactive(&mut self) -> Result<(), (String, String)> {
        let inactive_dump_log = self._tmp.path().join("inactive_dump_count");
        let inactive_dump = self._tmp.path().join("pw-dump-inactive");
        write_exec_script(
            &inactive_dump,
            &format!(
                "#!/bin/sh\necho x >> \"{}\"\necho '[]'\n",
                inactive_dump_log.display()
            ),
        )
        .map_err(|e| ("inactive-dump-script".to_owned(), e))?;
        let svc = PipeWireService::offline_with_programs(
            inactive_dump.to_string_lossy(),
            self.ok_wpctl.to_string_lossy(),
        );
        let _ = svc.set_volume_optimistic(self.rt.handle(), 40, 0.5);
        thread::sleep(SETTLE_WAIT);
        if count_lines(&inactive_dump_log) == 0 {
            return Err((
                "monitor-inactive-refreshes".to_owned(),
                format!(
                    "monitor-inactive volume write skipped pw-dump ({})",
                    self.dump_script.display()
                ),
            ));
        }
        Ok(())
    }
}
