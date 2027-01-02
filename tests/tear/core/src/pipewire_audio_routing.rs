// SPDX-License-Identifier: MIT

mod choices;
mod dump;
mod monitor;
mod pcm;
mod routing;

use std::collections::BTreeMap;
use std::path::PathBuf;

use kylver_services::pipewire::{
    AudioRouteStore, AudioStreamDirection, PipeWireService, SavedAudioDeviceTarget,
    SavedAudioRouteKey,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PwAction {
    ParseDump {
        scenario: dump::DumpScenario,
        shuffle_mode: u8,
    },
    ParseMalformedDump(String),
    ParsePactl {
        variant: u8,
    },
    RememberRoute {
        app_id: String,
        playback: bool,
        role: String,
        device_key: Option<String>,
        port: Option<String>,
    },
    ForgetDevice(String),
    ReloadRouteStore {
        corrupt_disk: bool,
    },
    ResolveTarget {
        playback: bool,
        device_key: String,
        port: Option<String>,
    },
    MoveStream {
        request_id: String,
        stream_id: u32,
        target_id: u32,
        playback: bool,
        stale_gen: bool,
        wrong_serial: bool,
        wrong_expected: bool,
    },
    PlanRestores,
    CheckVolumeMath {
        a_bits: i32,
        b_bits: i32,
        special: u8,
    },
    CheckPcmPeak {
        samples_s16: Vec<i16>,
        samples_f32_milli: Vec<i32>,
        trailing_bytes: Vec<u8>,
        inject_non_finite: bool,
    },
    MonitorNoopBatch {
        variant: u8,
    },
    MonitorVolumePatch {
        volume_milli: u16,
        muted: bool,
    },
    OptimisticVolumeWrite {
        fail_wpctl: bool,
        volume_milli: u16,
    },
    OptimisticVolumeInactive,
}

pub struct PwApp {
    pub _tmp: TempDir,
    pub store_path: PathBuf,
    pub service: PipeWireService,
    pub store: AudioRouteStore,
    pub expected_routes: BTreeMap<SavedAudioRouteKey, SavedAudioDeviceTarget>,
    pub rt: tokio::runtime::Runtime,
    monitor: Option<monitor::MonitorProbe>,
    pub err: Option<(String, String)>,
}

impl PwApp {
    fn ensure_monitor(&mut self) -> Result<&mut monitor::MonitorProbe, (String, String)> {
        if self.monitor.is_none() {
            let probe =
                monitor::MonitorProbe::start().map_err(|e| ("monitor-start".to_owned(), e))?;
            self.monitor = Some(probe);
        }
        Ok(self.monitor.as_mut().expect("monitor initialized"))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PwSnap {
    pub sinks: usize,
    pub sources: usize,
    pub streams: usize,
    pub saved_routes: usize,
    pub available: bool,
}

pub struct PwHost;

impl Host for PwHost {
    type App = PwApp;
    type Action = PwAction;
    type Reply = ();
    type Snap = PwSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<PwApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let store_path = tmp.path().join("audio-routes.toml");
        let service = PipeWireService::offline_with_route_store(store_path.clone());
        let store = AudioRouteStore::load_best_effort(store_path.clone());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", format!("rt failed: {e}")))?;

        let mut app = PwApp {
            _tmp: tmp,
            store_path,
            service,
            store,
            expected_routes: BTreeMap::new(),
            rt,
            monitor: None,
            err: None,
        };
        dump::apply_scenario(&mut app, dump::DumpScenario::Standard, 0);
        Ok(app)
    }

    fn act(&self, app: &mut PwApp, action: PwAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        dispatch_action(app, action);
        Ok(())
    }

    fn observe(&self, app: &PwApp, _ctx: &HostCtx) -> Option<PwSnap> {
        let snap = app.service.snapshot();
        Some(PwSnap {
            sinks: snap.sinks.len(),
            sources: snap.sources.len(),
            streams: snap.streams.len(),
            saved_routes: app.expected_routes.len(),
            available: snap.available,
        })
    }
}

fn dispatch_action(app: &mut PwApp, action: PwAction) {
    match action {
        PwAction::ParseDump {
            scenario,
            shuffle_mode,
        } => dump::apply_scenario(app, scenario, shuffle_mode),
        PwAction::ParseMalformedDump(raw) => dump::check_malformed(app, &raw),
        PwAction::ParsePactl { variant } => dump::check_pactl(app, variant),
        PwAction::RememberRoute {
            app_id,
            playback,
            role,
            device_key,
            port,
        } => routing::remember(
            app,
            routing::RememberSpec {
                app_id,
                direction: dir(playback),
                role_discriminator: role,
                device_key,
                port,
            },
        ),
        PwAction::ForgetDevice(key) => routing::forget_device(app, &key),
        PwAction::ReloadRouteStore { corrupt_disk } => routing::reload_store(app, corrupt_disk),
        other => dispatch_routing_or_math(app, other),
    }
}

fn dispatch_routing_or_math(app: &mut PwApp, action: PwAction) {
    match action {
        PwAction::ResolveTarget {
            playback,
            device_key,
            port,
        } => routing::check_resolve(app, dir(playback), &device_key, port),
        PwAction::MoveStream {
            request_id,
            stream_id,
            target_id,
            playback,
            stale_gen,
            wrong_serial,
            wrong_expected,
        } => routing::move_stream(
            app,
            routing::MoveSpec {
                request_id,
                stream_id,
                target_id,
                direction: dir(playback),
                stale_gen,
                wrong_serial,
                wrong_expected,
            },
        ),
        PwAction::PlanRestores => routing::check_plan_restores(app),
        PwAction::CheckVolumeMath {
            a_bits,
            b_bits,
            special,
        } => pcm::check_volume(
            app,
            pcm::VolumePair {
                a_bits,
                b_bits,
                special,
            },
        ),
        PwAction::CheckPcmPeak {
            samples_s16,
            samples_f32_milli,
            trailing_bytes,
            inject_non_finite,
        } => pcm::check_pcm(
            app,
            &pcm::PcmInput {
                samples_s16,
                samples_f32_milli,
                trailing_bytes,
                inject_non_finite,
            },
        ),
        PwAction::MonitorNoopBatch { variant } => {
            app.err = app
                .ensure_monitor()
                .and_then(|m| m.check_noop_batch(variant))
                .err();
        }
        PwAction::MonitorVolumePatch {
            volume_milli,
            muted,
        } => {
            app.err = app
                .ensure_monitor()
                .and_then(|m| m.check_volume_patch(volume_milli, muted))
                .err();
        }
        PwAction::OptimisticVolumeWrite {
            fail_wpctl,
            volume_milli,
        } => {
            app.err = app
                .ensure_monitor()
                .and_then(|m| m.check_optimistic_volume_write(fail_wpctl, volume_milli))
                .err();
        }
        PwAction::OptimisticVolumeInactive => {
            app.err = app
                .ensure_monitor()
                .and_then(|m| m.check_optimistic_volume_inactive())
                .err();
        }
        _ => {}
    }
}

const fn dir(playback: bool) -> AudioStreamDirection {
    if playback {
        AudioStreamDirection::Playback
    } else {
        AudioStreamDirection::Record
    }
}

pub struct PipeWireAudioRoutingTest;

impl Test for PipeWireAudioRoutingTest {
    type State = ();
    type Action = PwAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "pipewire-audio-routing".to_owned(),
            description: Some(
                "PipeWire dump parsing, snapshot determinism, AudioRouteStore persistence, routing validation, volume clamping, and PCM peak math".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["pw".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("pw", PwHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PwAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: PwAction) -> Result<(), Failure> {
        w.send("pw", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<PwApp>("pw");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        routing::check_invariants(app)?;
        dump::check_snapshot_invariants(&app.service.snapshot())
    }
}
