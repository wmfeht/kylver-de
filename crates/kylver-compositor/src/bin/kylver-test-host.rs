// SPDX-License-Identifier: MIT

mod hotplug;
mod recording;

use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle,
    backend::headless::{Relocation, SequenceRequest, WindowSample, spawn_headless_virtual},
    monitors::logical_output_size,
    spawn_headless,
};
use kylver_core::{OutputId, Size, WindowId};
use kylver_protocol::automation::command::{Event, Modifier};
use kylver_protocol::automation::{FrameError, read_frame, write_frame};
use kylver_protocol::ipc::OutputSummary;
use serde::Deserialize;
use serde_json::json;

const fn default_scale_120() -> u32 {
    120
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VirtualOutputSpec {
    size: [u32; 2],
    #[serde(default = "default_scale_120")]
    scale_120: u32,
    #[serde(default)]
    transform: u8,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    x: Option<i32>,
    #[serde(default)]
    y: Option<i32>,
}

const MAX_OUTPUT_COORD: i32 = 1_000_000;

impl VirtualOutputSpec {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=16_384).contains(&self.size[0]) && (1..=16_384).contains(&self.size[1]),
            "output size out of bounds"
        );
        ensure!(
            (60..=480).contains(&self.scale_120),
            "output scale_120 out of bounds"
        );
        ensure!(self.transform <= 3, "output transform out of bounds");
        if let Some(x) = self.x {
            ensure!(
                (-MAX_OUTPUT_COORD..=MAX_OUTPUT_COORD).contains(&x),
                "output x coordinate out of bounds"
            );
        }
        if let Some(y) = self.y {
            ensure!(
                (-MAX_OUTPUT_COORD..=MAX_OUTPUT_COORD).contains(&y),
                "output y coordinate out of bounds"
            );
        }
        Ok(())
    }

    fn summary(&self, name: String, x: i32, y: i32) -> OutputSummary {
        OutputSummary {
            name,
            width: self.size[0],
            height: self.size[1],
            refresh_mhz: 60_000,
            scale_120: self.scale_120,
            transform: self.transform,
            x: self.x.unwrap_or(x),
            y: self.y.unwrap_or(y),
            ..OutputSummary::default()
        }
    }
}

fn parse_output_layout(raw: &str) -> Result<Vec<VirtualOutputSpec>> {
    let specs: Vec<VirtualOutputSpec> =
        serde_json::from_str(raw).context("invalid --output-layout JSON")?;
    ensure!(!specs.is_empty(), "--output-layout must not be empty");
    for spec in &specs {
        spec.validate()?;
    }
    Ok(specs)
}

fn apply_output_layout(host: &HeadlessHandle, specs: &[VirtualOutputSpec]) -> Result<()> {
    let Some((first, rest)) = specs.split_first() else {
        return Ok(());
    };
    let snapshot = host.compositor_snapshot()?;
    let primary_name = snapshot
        .outputs
        .first()
        .map_or_else(|| "kylver-0".to_owned(), |o| o.name.clone());
    let primary = first.summary(first.name.clone().unwrap_or(primary_name), 0, 0);
    let configured = host.reconfigure_output(OutputId(1), primary)?;
    let mut cursor_x = configured
        .x
        .checked_add(
            logical_output_size(
                configured.width,
                configured.height,
                configured.scale_120,
                configured.transform,
            )
            .width,
        )
        .context("output layout x coordinate overflow")?;
    for (idx, spec) in rest.iter().enumerate() {
        let name = spec
            .name
            .clone()
            .unwrap_or_else(|| format!("kylver-{}", idx + 1));
        let summary = spec.summary(name, cursor_x, 0);
        let size = logical_output_size(
            summary.width,
            summary.height,
            summary.scale_120,
            summary.transform,
        );
        cursor_x = summary
            .x
            .checked_add(size.width)
            .context("output layout x coordinate overflow")?;
        host.add_virtual_output(summary)?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    window: u64,
    revision: u64,
    dry_run: bool,
    keys: Vec<(u32, Option<Modifier>)>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Request {
    Keys(Batch),
    Record {
        record_windows: Vec<u64>,
    },
    StopRecording {
        stop_recording: bool,
    },
    Click {
        window: u64,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        point: [u32; 2],
    },
    Pointer {
        window: u64,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        pointer: Event,
    },
    Relocate {
        relocate: u64,
        revision: u64,
        destination: Relocation,
        dry_run: bool,
    },
    Hotplug {
        hotplug_output: bool,
    },
    Advance {
        advance_ms: u64,
    },
    ApplicationSlot {
        application_slot: u64,
    },
    DialogOwner {
        dialog_owner: u64,
        parent: u64,
    },
    Sample {
        sample: u64,
    },
    Capture {
        capture: u64,
        revision: u64,
    },
    Sequence(SequenceRequest),
    SetModal {
        set_modal: u64,
        parent: u64,
    },
    SetLocked {
        set_locked: bool,
    },
}

fn take_flag_value(args: &mut Vec<PathBuf>, flag: &str) -> Result<Option<PathBuf>> {
    let Some(pos) = args.iter().position(|arg| arg.as_os_str() == flag) else {
        return Ok(None);
    };
    ensure!(pos + 1 < args.len(), "missing value for {flag}");
    let value = args.remove(pos + 1);
    args.remove(pos);
    Ok(Some(value))
}

fn launch() -> Result<(HeadlessHandle, Option<PathBuf>)> {
    let mut args = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let path = take_flag_value(&mut args, "--record")?;
    if let Some(ref record) = path {
        ensure!(record.is_absolute(), "expected an absolute recording path");
    }
    let output_layout = take_flag_value(&mut args, "--output-layout")?
        .map(|raw| {
            let text = raw.to_str().context("invalid --output-layout UTF-8")?;
            parse_output_layout(text)
        })
        .transpose()?;
    let spawn = if args.len() == 5 && args[4].as_os_str() == "virtual" {
        args.pop();
        spawn_headless_virtual
    } else {
        spawn_headless
    };
    ensure!(
        args.len() == 4 && args.iter().all(|a| a.is_absolute()),
        "expected absolute Wayland and control socket paths, layouts and workflows directories"
    );
    let initial_size = output_layout
        .as_ref()
        .and_then(|specs| specs.first())
        .map_or_else(
            || CompositorConfig::default().initial_size,
            |first| Size::new(first.size[0] as i32, first.size[1] as i32),
        );
    let host = spawn(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(
            args[0]
                .to_str()
                .context("invalid Wayland socket path")?
                .to_owned(),
        ),
        initial_size,
        control_socket: Some(args[1].clone()),
        layouts_dir: Some(args[2].clone()),
        workflows_dir: Some(args[3].clone()),
        ..CompositorConfig::default()
    })?;
    if let Some(specs) = &output_layout {
        apply_output_layout(&host, specs)?;
    }
    Ok((host, path))
}

struct ServerState<'a, 'env> {
    scope: &'a std::thread::Scope<'a, 'env>,
    host: &'a HeadlessHandle,
    path: Option<PathBuf>,
    recording: Option<recording::Recording<'a>>,
    auxiliary: hotplug::Auxiliary,
}

impl ServerState<'_, '_> {
    fn handle_request(&mut self, request: Request) -> Result<serde_json::Value> {
        match request {
            Request::Sequence(sequence) => Ok(serde_json::to_value(
                self.host.send_input_sequence(sequence)?,
            )?),
            Request::SetModal { set_modal, parent } => {
                let ok = self
                    .host
                    .set_window_modal(WindowId(set_modal), WindowId(parent))?;
                Ok(status_value(Some(ok)))
            }
            Request::SetLocked { set_locked } => Ok(status_value(Some(
                self.host.set_session_locked(set_locked)?,
            ))),
            Request::Record { record_windows } => Ok(self.start_recording(record_windows)),
            Request::StopRecording { stop_recording } => Ok(self.stop_recording(stop_recording)),
            Request::Hotplug { hotplug_output } => self.auxiliary.update(self.host, hotplug_output),
            Request::Advance { advance_ms } => match self.host.advance_animations(advance_ms)? {
                Some(ms) => Ok(json!({"status":"advanced","virtual_ms":ms})),
                None => Ok(status_value(Some(false))),
            },
            Request::Sample { sample } => {
                Ok(sample_value(self.host.poll_window_frame(WindowId(sample))?))
            }
            other => self.handle_window_request(other),
        }
    }

    fn handle_window_request(&self, request: Request) -> Result<serde_json::Value> {
        match request {
            Request::Relocate {
                relocate,
                revision,
                destination,
                dry_run,
            } => Ok(
                if self
                    .host
                    .relocate_window(WindowId(relocate), revision, destination, dry_run)?
                {
                    json!({"status":"moved"})
                } else {
                    status_value(Some(false))
                },
            ),
            Request::ApplicationSlot { application_slot } => Ok(bound_value(
                self.host.application_slot(WindowId(application_slot))?,
            )),
            Request::DialogOwner {
                dialog_owner,
                parent,
            } => Ok(bound_value(
                self.host
                    .dialog_owner(WindowId(dialog_owner), WindowId(parent))?,
            )),
            Request::Click {
                window,
                revision,
                dry_run,
                frame_id,
                point,
            } => Ok(status_value(self.host.click_window_pixel(
                WindowId(window),
                revision,
                dry_run,
                frame_id,
                point,
            )?)),
            Request::Pointer {
                window,
                revision,
                dry_run,
                frame_id,
                pointer,
            } => Ok(status_value(self.host.send_window_pointer(
                WindowId(window),
                revision,
                dry_run,
                frame_id,
                pointer,
            )?)),
            Request::Keys(batch) => Ok(status_value(Some(self.host.send_window_keys(
                WindowId(batch.window),
                batch.revision,
                batch.dry_run,
                batch.keys,
            )?))),
            _ => unreachable!("handled by handle_request or binary frame path"),
        }
    }

    fn start_recording(&mut self, record_windows: Vec<u64>) -> serde_json::Value {
        let Some(destination) = self.path.as_ref() else {
            return status_value(Some(false));
        };
        let Ok(worker) =
            recording::Recording::start(self.scope, self.host, destination, record_windows)
        else {
            return status_value(Some(false));
        };
        self.path = None;
        self.recording = Some(worker);
        json!({"status":"recording"})
    }

    fn stop_recording(&mut self, stop_recording: bool) -> serde_json::Value {
        if !stop_recording {
            return status_value(Some(false));
        }
        let Some(worker) = self.recording.take() else {
            return status_value(Some(false));
        };
        match worker
            .finish()
            .inspect_err(|reason| eprintln!("Recording failed: {reason}"))
        {
            Ok(frames) => json!({"status":"recorded","frames":frames}),
            Err(_) => status_value(Some(false)),
        }
    }
}

fn status_value(accepted: Option<bool>) -> serde_json::Value {
    let status = match accepted {
        Some(true) => "accepted",
        Some(false) => "blocked",
        None => "stale",
    };
    json!({"status": status})
}

fn bound_value(slot: Option<u8>) -> serde_json::Value {
    match slot {
        Some(slot) => json!({"status":"bound","slot":slot}),
        None => status_value(Some(false)),
    }
}

fn sample_value(sample: Option<WindowSample>) -> serde_json::Value {
    match sample {
        Some(WindowSample::Frame(id)) => json!({"status":"sampled","frame_id":id}),
        Some(WindowSample::Pending) => json!({"status":"pending"}),
        None => json!({"status":"blocked"}),
    }
}

fn serve<'a>(
    scope: &'a std::thread::Scope<'a, '_>,
    host: &'a HeadlessHandle,
    path: Option<PathBuf>,
) -> Result<()> {
    let mut state = ServerState {
        scope,
        host,
        path,
        recording: None,
        auxiliary: hotplug::Auxiliary::default(),
    };
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let reply = match read_frame::<Request>(&mut input, 16_384) {
            Ok(Some(Request::Capture { capture, revision })) => {
                if let Some((frame_id, pixels)) =
                    host.capture_window(WindowId(capture), revision)?
                {
                    write_frame(
                        &mut output,
                        &json!({"status":"captured","frame_id":frame_id,"size":pixels.dimensions()}),
                        128,
                    )?;
                    output.write_all(pixels.as_raw())?;
                    output.flush()?;
                    continue;
                }
                status_value(Some(false))
            }
            Ok(Some(request)) => state.handle_request(request)?,
            Ok(None) => return Ok(()),
            Err(FrameError::Malformed) => status_value(Some(false)),
            Err(error) => return Err(error.into()),
        };
        write_frame(&mut output, &reply, 512)?;
    }
}

fn main() -> Result<()> {
    let (host, path) = launch()?;
    std::thread::scope(|scope| serve(scope, &host, path))?;
    host.stop()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocate_requires_one_explicit_destination() {
        let decode = serde_json::from_value::<Request>;
        let request = |destination| json!({"relocate":4,"revision":9,"destination":destination,"dry_run":false});
        for valid in [json!({"workspace":2}), json!({"output":"kylver-1"})] {
            assert!(matches!(
                decode(request(valid)),
                Ok(Request::Relocate { .. })
            ));
        }
        for invalid in [
            json!({}),
            json!({"workspace":-1}),
            json!({"workspace":1,"output":"kylver-1"}),
            json!({"output":1}),
        ] {
            assert!(decode(request(invalid)).is_err());
        }
        for key in ["relocate", "revision", "dry_run"] {
            let mut incomplete = request(json!({"workspace":2}));
            incomplete
                .as_object_mut()
                .expect("request object")
                .remove(key);
            assert!(decode(incomplete).is_err());
        }
    }

    #[test]
    fn recordings_accept_ids_and_stop_only() {
        let decode = serde_json::from_value::<Request>;
        assert!(matches!(
            decode(json!({"record_windows":[1,2]})),
            Ok(Request::Record { .. })
        ));
        assert!(matches!(
            decode(json!({"stop_recording":true})),
            Ok(Request::StopRecording {
                stop_recording: true
            })
        ));
        for invalid in [
            json!({"record_windows":[1],"path":"leak.mp4"}),
            json!({"record_windows":["3"]}),
            json!({"record_windows":[-1]}),
            json!({"record_windows":[1],"stop_recording":true}),
            json!({"stop_recording":1}),
            json!({"stop_recording":true,"path":"video.mp4"}),
        ] {
            assert!(decode(invalid).is_err());
        }
    }

    #[test]
    fn application_slot_requires_a_window_id_only() {
        let decode = serde_json::from_value::<Request>;
        assert!(matches!(
            decode(json!({"application_slot":42})),
            Ok(Request::ApplicationSlot {
                application_slot: 42
            })
        ));
        for value in [
            json!({"application_slot":"1"}),
            json!({"application_slot":-1}),
            json!({"application_slot":33,"slot":2}),
            json!({"application_slot":33,"sample":33}),
        ] {
            assert!(decode(value).is_err());
        }
    }

    #[test]
    fn dialog_owner_requires_exactly_two_window_ids() {
        let decode = serde_json::from_value::<Request>;
        assert!(matches!(
            decode(json!({"dialog_owner":42,"parent":41})),
            Ok(Request::DialogOwner {
                dialog_owner: 42,
                parent: 41
            })
        ));
        for value in [
            json!({"dialog_owner":42}),
            json!({"parent":41}),
            json!({"dialog_owner":"42","parent":41}),
            json!({"dialog_owner":42,"parent":-1}),
            json!({"dialog_owner":42,"parent":41,"slot":2}),
            json!({"dialog_owner":42,"parent":41,"application_slot":42}),
            json!([42, 41]),
        ] {
            assert!(decode(value).is_err());
        }
    }

    #[test]
    fn legacy_click_and_pixel_gesture_packets_are_distinct_and_strict() {
        let mut request =
            json!({"window":1,"revision":2,"dry_run":true,"frame_id":3,"point":[4,5]});
        let decode = |packet: &serde_json::Value| serde_json::from_value::<Request>(packet.clone());
        assert!(matches!(
            decode(&request),
            Ok(Request::Click { point: [4, 5], .. })
        ));
        request["pointer"] = json!({"hover_px":[4,5]});
        assert!(decode(&request).is_err());
        request.as_object_mut().expect("packet").remove("point");
        assert!(matches!(
            decode(&request),
            Ok(Request::Pointer {
                pointer: Event::HoverPx { hover_px: [4, 5] },
                ..
            })
        ));
        request["pointer"]["down"] = json!(0x110);
        assert!(decode(&request).is_err());
    }

    #[test]
    fn sequence_and_output_layout_requests_validate_strictly() {
        let decode = serde_json::from_value::<Request>;
        assert!(matches!(
            decode(json!({
                "window": 1,
                "revision": 2,
                "route": "compositor",
                "steps": [
                    {"kind": "key", "key": 46, "modifiers": ["ctrl", "shift"]},
                    {"kind": "key", "key": 28, "action": "tap", "before": "mark_modal"}
                ]
            })),
            Ok(Request::Sequence(_))
        ));
        assert!(matches!(
            decode(json!({"set_modal": 9, "parent": 4})),
            Ok(Request::SetModal {
                set_modal: 9,
                parent: 4
            })
        ));
        assert!(matches!(
            decode(json!({"set_locked": true})),
            Ok(Request::SetLocked { set_locked: true })
        ));
        assert!(decode(json!({"window": 1, "revision": 2, "steps": [], "extra": true})).is_err());

        let parsed = parse_output_layout(
            r#"[{"size":[1280,720],"scale_120":150,"transform":1},{"size":[800,600]}]"#,
        )
        .expect("layout");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].scale_120, 150);
        assert_eq!(parsed[1].scale_120, 120);
        assert!(parse_output_layout("[]").is_err());
        assert!(parse_output_layout(r#"[{"size":[0,720]}]"#).is_err());
        assert!(parse_output_layout(r#"[{"size":[800,600],"transform":4}]"#).is_err());
        assert!(parse_output_layout(r#"[{"size":[800,600],"scale_120":10}]"#).is_err());
        assert!(parse_output_layout(r#"[{"size":[800,600],"x":2147483647}]"#).is_err());
        assert!(parse_output_layout(r#"[{"size":[800,600],"y":-2147483648}]"#).is_err());
        assert!(parse_output_layout(r#"[{"size":[800,600],"x":-1280,"y":0}]"#).is_ok());
    }
}
