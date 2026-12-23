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
    backend::headless::{Relocation, WindowSample, spawn_headless_virtual},
    spawn_headless,
};
use kylver_core::WindowId;
use kylver_protocol::automation::command::{Event, Modifier};
use kylver_protocol::automation::{FrameError, read_frame, write_frame};
use serde::Deserialize;
use serde_json::json;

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
}

fn launch() -> Result<(HeadlessHandle, Option<PathBuf>)> {
    let mut args = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let path = if args.len() >= 2 && args[args.len() - 2].as_os_str() == "--record" {
        let path = args.pop().context("missing recording path")?;
        ensure!(path.is_absolute(), "expected an absolute recording path");
        args.pop();
        Some(path)
    } else {
        None
    };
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
    let host = spawn(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(
            args[0]
                .to_str()
                .context("invalid Wayland socket path")?
                .to_owned(),
        ),
        control_socket: Some(args[1].clone()),
        layouts_dir: Some(args[2].clone()),
        workflows_dir: Some(args[3].clone()),
        ..CompositorConfig::default()
    })?;
    Ok((host, path))
}

fn serve<'a>(
    scope: &'a std::thread::Scope<'a, '_>,
    host: &'a HeadlessHandle,
    mut path: Option<PathBuf>,
) -> Result<()> {
    let mut recording = None;
    let mut auxiliary = hotplug::Auxiliary::default();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let accepted = match read_frame::<Request>(&mut input, 4096) {
            Ok(Some(Request::Record { record_windows })) => {
                if let Some(destination) = path.as_ref()
                    && let Ok(worker) =
                        recording::Recording::start(scope, host, destination, record_windows)
                {
                    path = None;
                    recording = Some(worker);
                    write_frame(&mut output, &json!({"status":"recording"}), 128)?;
                    continue;
                }
                Some(false)
            }
            Ok(Some(Request::StopRecording { stop_recording })) => {
                if stop_recording
                    && let Some(worker) = recording.take()
                    && let Ok(frames) = worker
                        .finish()
                        .inspect_err(|reason| eprintln!("Recording failed: {reason}"))
                {
                    write_frame(
                        &mut output,
                        &json!({"status":"recorded","frames":frames}),
                        128,
                    )?;
                    continue;
                }
                Some(false)
            }
            Ok(Some(Request::Relocate {
                relocate,
                revision,
                destination,
                dry_run,
            })) => {
                if host.relocate_window(WindowId(relocate), revision, destination, dry_run)? {
                    write_frame(&mut output, &json!({"status":"moved"}), 128)?;
                    continue;
                }
                Some(false)
            }
            Ok(Some(Request::Hotplug { hotplug_output })) => {
                let result = auxiliary.update(host, hotplug_output)?;
                write_frame(&mut output, &result, 128)?;
                continue;
            }
            Ok(Some(Request::Advance { advance_ms })) => {
                if let Some(ms) = host.advance_animations(advance_ms)? {
                    write_frame(
                        &mut output,
                        &json!({"status":"advanced","virtual_ms":ms}),
                        128,
                    )?;
                    continue;
                }
                Some(false)
            }
            Ok(Some(Request::ApplicationSlot { application_slot })) => {
                if let Some(slot) = host.application_slot(WindowId(application_slot))? {
                    write_frame(&mut output, &json!({"status":"bound","slot":slot}), 128)?;
                    continue;
                }
                Some(false)
            }
            Ok(Some(Request::DialogOwner {
                dialog_owner,
                parent,
            })) => {
                if let Some(slot) = host.dialog_owner(WindowId(dialog_owner), WindowId(parent))? {
                    write_frame(&mut output, &json!({"status":"bound","slot":slot}), 128)?;
                    continue;
                }
                Some(false)
            }
            Ok(Some(Request::Sample { sample })) => {
                let result = match host.poll_window_frame(WindowId(sample))? {
                    Some(WindowSample::Frame(id)) => json!({"status":"sampled","frame_id":id}),
                    Some(WindowSample::Pending) => json!({"status":"pending"}),
                    None => json!({"status":"blocked"}),
                };
                write_frame(&mut output, &result, 128)?;
                continue;
            }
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
                Some(false)
            }
            Ok(Some(Request::Click {
                window,
                revision,
                dry_run,
                frame_id,
                point,
            })) => host.click_window_pixel(WindowId(window), revision, dry_run, frame_id, point)?,
            Ok(Some(Request::Pointer {
                window,
                revision,
                dry_run,
                frame_id,
                pointer,
            })) => {
                host.send_window_pointer(WindowId(window), revision, dry_run, frame_id, pointer)?
            }
            Ok(Some(Request::Keys(batch))) => Some(host.send_window_keys(
                WindowId(batch.window),
                batch.revision,
                batch.dry_run,
                batch.keys,
            )?),
            Ok(None) => return Ok(()),
            Err(FrameError::Malformed) => Some(false),
            Err(error) => return Err(error.into()),
        };
        let status = match accepted {
            Some(true) => "accepted",
            Some(false) => "blocked",
            None => "stale",
        };
        write_frame(&mut output, &json!({"status":status}), 128)?;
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
}
