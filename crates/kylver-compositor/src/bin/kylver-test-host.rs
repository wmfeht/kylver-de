// SPDX-License-Identifier: MIT

use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, backend::headless::spawn_headless_virtual,
    spawn_headless,
};
use kylver_core::WindowId;
use kylver_protocol::automation::command::Modifier;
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
    Click {
        window: u64,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        point: [u32; 2],
    },
    Advance {
        advance_ms: u64,
    },
    Sample {
        sample: u64,
    },
    Capture {
        capture: u64,
        revision: u64,
    },
}

fn launch() -> Result<HeadlessHandle> {
    let mut args = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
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
    spawn(CompositorConfig {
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
    })
}

fn serve(host: &HeadlessHandle) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let accepted = match read_frame::<Request>(&mut input, 4096) {
            Ok(Some(Request::Advance { advance_ms })) => {
                if let Some(ms) = host.advance_animations(advance_ms)? {
                    write_frame(
                        &mut output,
                        &json!({"status":"advanced","virtual_ms":ms}),
                        128,
                    )?;
                    continue;
                }
                false
            }
            Ok(Some(Request::Sample { sample })) => {
                if let Some(id) = host.sample_window(WindowId(sample))? {
                    write_frame(&mut output, &json!({"status":"sampled","frame_id":id}), 128)?;
                    continue;
                }
                false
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
                false
            }
            Ok(Some(Request::Click {
                window,
                revision,
                dry_run,
                frame_id,
                point,
            })) => {
                match host.click_window_pixel(
                    WindowId(window),
                    revision,
                    dry_run,
                    frame_id,
                    point,
                )? {
                    Some(accepted) => accepted,
                    None => {
                        write_frame(&mut output, &json!({"status":"stale"}), 128)?;
                        continue;
                    }
                }
            }
            Ok(Some(Request::Keys(batch))) => host.send_window_keys(
                WindowId(batch.window),
                batch.revision,
                batch.dry_run,
                batch.keys,
            )?,
            Ok(None) => return Ok(()),
            Err(FrameError::Malformed) => false,
            Err(error) => return Err(error.into()),
        };
        let status = if accepted { "accepted" } else { "blocked" };
        write_frame(&mut output, &json!({"status":status}), 128)?;
    }
}

fn main() -> Result<()> {
    let host = launch()?;
    serve(&host)?;
    host.stop()
}
